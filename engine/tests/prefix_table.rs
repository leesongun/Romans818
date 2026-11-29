use shark_engine::{
    BoardSize, Game, Player, Position, SearchLimits, Searcher,
    topology::{
        self, Graph,
        capture::Normalization,
        census::{CensusLimits, ReducedSpace},
    },
};
use std::collections::HashMap;

fn limits() -> CensusLimits {
    CensusLimits {
        time: None,
        ..CensusLimits::default()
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
    let mut value = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut next = p;
        next.play(mv).unwrap();
        let v = minimax(next, memo);
        value = if p.player() == Player::Zero {
            value.max(v)
        } else {
            value.min(v)
        };
    }
    memo.insert(key, value);
    value
}

#[test]
fn normalized_complete_table_covers_all_small_positions_scores_and_optimal_actions() {
    let size = BoardSize::new(2).unwrap();
    let space = ReducedSpace::enumerate_with(
        Graph::from_position(Position::new(size)),
        Normalization::CapturePrefixes,
        limits(),
    );
    assert!(space.complete(), "{}", space.stopped());
    assert!(space.prefix_captures() > 0);
    assert!(space.states().len() < 192);
    let table = space.solve().unwrap();
    table.verify(limits()).unwrap();
    assert_eq!(table.normalization(), Normalization::CapturePrefixes);
    let mut reference = HashMap::new();
    let mut transformed = 0;
    for remaining in 0..=size.edge_mask() {
        let p = position(size, remaining);
        let probe = table
            .probe(Graph::from_position(p))
            .expect("normal form missing");
        transformed += usize::from(probe.prefix_captures > 0);
        let expected = minimax(p, &mut reference);
        let projected = p.margin()
            + if p.player() == Player::Zero {
                probe.value
            } else {
                -probe.value
            };
        assert_eq!(projected, expected);
        assert_eq!(
            probe.value,
            i16::from(probe.prefix_captures) + table.lookup(probe.canonical_key).unwrap().value
        );
        if let Some(action) = probe.best {
            let mv = topology::physical_action(p, action).unwrap();
            let mut next = p;
            next.play(mv).unwrap();
            assert_eq!(
                minimax(next, &mut reference),
                expected,
                "suboptimal {mv} at {:x}",
                p.drawn()
            );
        } else {
            assert!(p.is_over());
        }
    }
    assert!(transformed > 1000);

    // A tiny normalized table can cover a larger graph after removing an
    // exact prefix, even beyond the file's stored coin/edge maxima.
    let large = BoardSize::FIVE;
    let mut remaining = 0;
    for row in 0..5 {
        for col in [1, 3, 5] {
            remaining |= 1
                << shark_engine::Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(large)
                    .unwrap();
        }
    }
    let p = position(large, remaining);
    assert_eq!(p.completed_boxes(), 0);
    assert!(p.remaining_edges() > table.max_edges());
    let mut search = Searcher::new(large, 0)
        .unwrap()
        .with_reduced_table(std::sync::Arc::new(table));
    let result = search
        .analyze(
            p,
            SearchLimits {
                time: None,
                nodes: Some(1),
                depth: 0,
                cancel: None,
            },
        )
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 25);
    assert_eq!(result.nodes, 1);
    assert_eq!(result.reduced_hits, 1);
    assert!(p.preview(result.best_move.unwrap()).unwrap().captures() > 0);
}

#[test]
fn capture_and_handout_transitions_to_one_core_are_not_merged() {
    let record = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/handout.r818"),
    )
    .unwrap();
    let p = Game::from_record(&record).unwrap().position();
    let space = ReducedSpace::enumerate_with(
        Graph::from_position(p),
        Normalization::CapturePrefixes,
        limits(),
    );
    assert!(space.complete());
    let transitions = &space.states()[0].transitions;
    assert!(
        transitions.iter().any(|a| transitions
            .iter()
            .any(|b| a.child == b.child && (a.captures > 0) != (b.captures > 0))),
        "take and handout policies were lost"
    );
    let table = space.solve().unwrap();
    table.verify(limits()).unwrap();
    let probe = table.probe(Graph::from_position(p)).unwrap();
    assert_eq!(probe.value, 3);
    let mv = topology::physical_action(p, probe.best.unwrap()).unwrap();
    assert_eq!(mv, "BK".parse().unwrap());
    assert_eq!(p.preview(mv).unwrap().captures(), 0);
}

#[test]
fn root_prefix_values_are_added_and_partial_normalized_work_is_not_a_proof() {
    let size = BoardSize::FIVE;
    let remaining = 0x0430_000f_9080_0000;
    let p = position(size, remaining);
    let space = ReducedSpace::enumerate_with(
        Graph::from_position(p),
        Normalization::CapturePrefixes,
        limits(),
    );
    assert!(space.complete());
    assert_eq!(space.root().captures, 4);
    let table = space.solve().unwrap();
    let root = table.lookup(space.root().key).unwrap();
    assert_eq!(root.value + 4, 5);
    assert_eq!(table.probe(Graph::from_position(p)).unwrap().value, 5);
    let incomplete = ReducedSpace::enumerate_with(
        Graph::from_position(Position::default()),
        Normalization::CapturePrefixes,
        CensusLimits {
            states: 1,
            ..limits()
        },
    );
    assert!(!incomplete.complete());
    assert!(incomplete.solve().is_err());
    let labels = ReducedSpace::enumerate_with(
        Graph::from_position(Position::new(BoardSize::new(2).unwrap())),
        Normalization::CapturePrefixes,
        CensusLimits {
            canonical_branches: 0,
            ..limits()
        },
    );
    assert!(!labels.complete());
    assert!(labels.solve().is_err());
}

#[test]
fn exact_table_unions_add_coverage_and_preserve_overlapping_proofs() {
    let small = BoardSize::new(2).unwrap();
    let one = BoardSize::new(1).unwrap();
    let table = ReducedSpace::enumerate_with(
        Graph::from_position(Position::new(small)),
        Normalization::CapturePrefixes,
        limits(),
    )
    .solve()
    .unwrap();
    let extra = ReducedSpace::enumerate_with(
        Graph::from_position(Position::new(one)),
        Normalization::CapturePrefixes,
        limits(),
    )
    .solve()
    .unwrap();
    assert!(
        table
            .probe(Graph::from_position(Position::new(one)))
            .is_none()
    );
    let merged = table.merge(&extra, limits()).unwrap();
    merged.verify(limits()).unwrap();
    assert!(merged.len() > table.len());
    assert_eq!(
        merged
            .probe(Graph::from_position(Position::new(one)))
            .unwrap()
            .value,
        -1
    );
    assert_eq!(
        merged
            .probe(Graph::from_position(Position::new(small)))
            .unwrap()
            .value,
        2
    );
    let same = table
        .merge(
            &table,
            CensusLimits {
                states: table.len(),
                ..limits()
            },
        )
        .unwrap();
    assert_eq!(same.len(), table.len());
    assert_eq!(same.packed_bytes(), table.packed_bytes());
    assert!(
        table
            .merge(
                &extra,
                CensusLimits {
                    states: table.len(),
                    ..limits()
                }
            )
            .is_err()
    );
    assert!(
        table
            .merge(
                &extra,
                CensusLimits {
                    time: Some(std::time::Duration::ZERO),
                    ..limits()
                }
            )
            .is_err()
    );
    let raw = ReducedSpace::enumerate(Graph::from_position(Position::new(one)), limits())
        .solve()
        .unwrap();
    assert!(table.merge(&raw, limits()).is_err());
}
