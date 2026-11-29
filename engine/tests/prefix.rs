use shark_engine::{
    BoardSize, Player, Position,
    topology::{Graph, capture},
};
use std::collections::HashMap;

fn graph_value(graph: Graph, memo: &mut HashMap<Graph, i16>) -> i16 {
    if graph.coins() == 0 {
        return 0;
    }
    if let Some(&v) = memo.get(&graph) {
        return v;
    }
    let mut best = i16::MIN;
    for action in graph.moves() {
        let (child, c) = graph.play(action).unwrap();
        let v = graph_value(child, memo);
        best = best.max(if c > 0 { i16::from(c) + v } else { -v });
    }
    memo.insert(graph, best);
    best
}
fn position(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    p
}
fn full_score(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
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
            full_score(next, memo)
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
fn check(graph: Graph, memo: &mut HashMap<Graph, i16>) {
    let before = graph_value(graph, memo);
    let prefix = capture::normalize(graph);
    assert_eq!(
        before,
        i16::from(prefix.captures) + graph_value(prefix.graph, memo),
        "{graph:?}"
    );
    assert_eq!(capture::normalize(prefix.graph).captures, 0);
    assert_eq!(graph.coins(), prefix.graph.coins() + prefix.captures);
    if let Some(first) = prefix.first {
        let (child, c) = graph.play(first).unwrap();
        assert!(c > 0);
        assert_eq!(before, i16::from(c) + graph_value(child, memo));
    }
}

#[test]
fn every_two_board_position_preserves_its_independent_full_score_value() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    let mut graph_reference = HashMap::new();
    let mut reductions = 0;
    for drawn in 0..=size.edge_mask() {
        let p = position(size, drawn);
        let graph = Graph::from_position(p);
        let prefix = capture::normalize(graph);
        reductions += usize::from(prefix.captures > 0);
        let value = i16::from(prefix.captures) + graph_value(prefix.graph, &mut graph_reference);
        let projected = p.margin()
            + if p.player() == Player::Zero {
                value
            } else {
                -value
            };
        assert_eq!(projected, full_score(p, &mut reference), "drawn={drawn:x}");
        check(graph, &mut graph_reference);
    }
    assert!(reductions > 1000);
}

#[test]
fn every_valid_graph_with_four_or_fewer_coins_matches_plain_minimax() {
    let mut memo = HashMap::new();
    let mut tested = 0;
    for n in 0..=4usize {
        let pairs = (0..n)
            .flat_map(|v| (v + 1..n).map(move |w| (v, w)))
            .collect::<Vec<_>>();
        for bits in 0..1usize << pairs.len() {
            let mut links = [0; 25];
            for (i, &(v, w)) in pairs.iter().enumerate() {
                if bits & (1 << i) != 0 {
                    links[v] |= 1 << w;
                    links[w] |= 1 << v;
                }
            }
            for code in 0..5usize.pow(n as u32) {
                let mut remaining = code;
                let mut ground = [0; 25];
                for slot in &mut ground[..n] {
                    *slot = (remaining % 5) as u8;
                    remaining /= 5;
                }
                if let Ok(graph) = Graph::new(n as u8, links, ground) {
                    check(graph, &mut memo);
                    tested += 1;
                }
            }
        }
    }
    assert!(tested > 1000);
}

#[test]
fn longer_paths_and_junctions_keep_the_handout_choice_and_score_offset() {
    let size = BoardSize::FIVE;
    let mut memo = HashMap::new();
    // The capture at the junction must remain available after the long path's
    // safe prefix; committing to taking/handing out the entire path gives +3
    // instead of the true +5 at this position.
    let graph = Graph::from_drawn(size, size.edge_mask() ^ 0x0430_000f_9080_0000).unwrap();
    check(graph, &mut memo);
    let prefix = capture::normalize(graph);
    assert_eq!(graph_value(graph, &mut memo), 5);
    assert_eq!(prefix.captures, 4);
    let normalized = capture::Normalization::CapturePrefixes.apply(graph, 1000);
    assert!(normalized.complete);
    assert_eq!(
        i16::from(normalized.captures) + graph_value(normalized.key.graph().unwrap(), &mut memo),
        5
    );
    let first = normalized.first.unwrap();
    let (child, c) = graph.play(first).unwrap();
    assert_eq!(i16::from(c) + graph_value(child, &mut memo), 5);

    // Each row is an independent grounded path. Open a long path and verify
    // both its prefix and the surviving two-coin handout.
    let mut remaining = 0u64;
    for row in [0, 2] {
        for col in 0..=5 {
            remaining |= 1
                << shark_engine::Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(size)
                    .unwrap();
        }
    }
    let mut p = position(size, size.edge_mask() ^ remaining);
    p.play("BA".parse().unwrap()).unwrap();
    let graph = Graph::from_position(p);
    check(graph, &mut memo);
    let prefix = capture::normalize(graph);
    assert_eq!(prefix.captures, 3);
    assert!(prefix.first.is_some());
    assert!(capture::forced_move(prefix.graph).is_none());
    assert_eq!(graph_value(graph, &mut memo), 6);

    // An opened six-box loop is a path with two capturable ends. Its
    // four-box handout must survive while another five-chain is unopened.
    let mut links = [0u32; 25];
    let mut ground = [0; 25];
    for path in [0..6, 6..11] {
        for v in path.start..path.end - 1 {
            links[v] |= 1 << (v + 1);
            links[v + 1] |= 1 << v;
        }
    }
    ground[6] = 1;
    ground[10] = 1;
    let graph = Graph::new(11, links, ground).unwrap();
    check(graph, &mut memo);
    assert_eq!(capture::normalize(graph).captures, 2);
    assert_eq!(graph_value(graph, &mut memo), 3);

    let mut random = 818u64;
    for _ in 0..160 {
        let mut remaining = 0u64;
        while remaining.count_ones() < 10 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            remaining |= 1 << ((random >> 32) % 60);
        }
        check(
            Graph::from_drawn(size, size.edge_mask() ^ remaining).unwrap(),
            &mut memo,
        );
    }
}

#[test]
fn canonical_normalization_is_label_invariant_and_maps_residual_actions_to_the_input() {
    let size = BoardSize::FIVE;
    let mut random = 818u64;
    for _ in 0..80 {
        let mut remaining = 0u64;
        while remaining.count_ones() < 10 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            remaining |= 1u64 << ((random >> 32) % 60);
        }
        let graph = Graph::from_drawn(size, size.edge_mask() ^ remaining).unwrap();
        let expected = capture::Normalization::CapturePrefixes.apply(graph, 1000);
        assert!(expected.complete);
        let mut order = (0..usize::from(graph.coins())).collect::<Vec<_>>();
        for i in (1..order.len()).rev() {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, (random as usize) % (i + 1));
        }
        let mut original = [0u32; 25];
        for action in graph.moves() {
            if let Some(other) = action.other {
                original[usize::from(action.coin)] |= 1 << other;
                original[usize::from(other)] |= 1 << action.coin;
            }
        }
        let mut links = [0u32; 25];
        let mut ground = [0; 25];
        for (v, &source) in order.iter().enumerate() {
            ground[v] = graph.degree(source as u8).unwrap() - original[source].count_ones() as u8;
            for (w, &other) in order.iter().enumerate() {
                if original[source] & (1 << other) != 0 {
                    links[v] |= 1 << w;
                }
            }
        }
        let transformed = Graph::new(graph.coins(), links, ground).unwrap();
        let normalized = capture::Normalization::CapturePrefixes.apply(transformed, 1000);
        assert!(normalized.complete);
        assert_eq!(normalized.key, expected.key);
        assert_eq!(normalized.captures, expected.captures);
        assert!(normalized.branches <= 1000);
        for action in normalized.key.graph().unwrap().moves() {
            assert!(
                transformed
                    .play(normalized.map_action(action).unwrap())
                    .is_ok()
            );
        }
        if let Some(first) = normalized.first {
            assert!(transformed.play(first).unwrap().1 > 0);
        }
    }
}

#[test]
fn native_prefix_search_and_its_budgeted_proofs_match_the_full_score_game() {
    use shark_engine::{SearchLimits, Searcher, evaluation::Evaluation};
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    let mut hits = 0;
    let unlimited = SearchLimits {
        time: None,
        nodes: None,
        depth: 60,
        cancel: None,
    };
    for bytes in [0, 8192] {
        for topology in [0, 24] {
            let mut search = Searcher::new(size, bytes)
                .unwrap()
                .with_topology_limit(topology)
                .unwrap()
                .with_capture_oracle(false)
                .with_capture_prefixes(true);
            for drawn in 0..=size.edge_mask() {
                let p = position(size, drawn);
                let expected = full_score(p, &mut reference);
                let result = search.analyze(p, unlimited.clone()).unwrap();
                hits += result.prefix_hits;
                assert!(result.exact);
                assert_eq!(result.projected_margin(p), expected, "drawn={drawn:x}");
                if let Some(mv) = result.best_move {
                    let mut next = p;
                    next.play(mv).unwrap();
                    assert_eq!(
                        full_score(next, &mut reference),
                        expected,
                        "suboptimal {mv} at {drawn:x}"
                    );
                }
            }
        }
    }
    assert!(hits > 1000);
    for drawn in (0..=size.edge_mask()).step_by(71) {
        let p = position(size, drawn);
        let expected = full_score(p, &mut reference);
        for depth in [0, 1, 2] {
            for nodes in [1, 8, 64] {
                let result = Searcher::new(size, 512)
                    .unwrap()
                    .with_capture_oracle(false)
                    .with_capture_prefixes(true)
                    .with_evaluation(Evaluation::Playout)
                    .analyze(
                        p,
                        SearchLimits {
                            nodes: Some(nodes),
                            depth,
                            ..unlimited.clone()
                        },
                    )
                    .unwrap();
                assert!(result.nodes <= nodes);
                if result.exact {
                    assert_eq!(result.projected_margin(p), expected);
                    if let Some(mv) = result.best_move {
                        let mut next = p;
                        next.play(mv).unwrap();
                        assert_eq!(full_score(next, &mut reference), expected);
                    }
                }
            }
        }
    }
}

#[test]
fn the_default_player_reduces_a_junction_prefix_before_the_depth_horizon() {
    use shark_engine::{SearchLimits, Searcher};
    let size = BoardSize::FIVE;
    let p = position(size, size.edge_mask() ^ 0x0430_000f_9080_0000);
    let result = Searcher::new(size, 0)
        .unwrap()
        .analyze(
            p,
            SearchLimits {
                time: None,
                nodes: Some(2),
                depth: 0,
                cancel: None,
            },
        )
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 5);
    assert_eq!(result.nodes, 2);
    assert_eq!(result.prefix_hits, 1);
    assert_eq!(result.prefix_boxes, 4);
    assert!(p.preview(result.best_move.unwrap()).unwrap().captures() > 0);
}
