use shark_engine::{
    BoardSize,
    topology::{Graph, capture::Normalization, physical_actions},
};

fn check(size: BoardSize, drawn: u64) {
    let input = Graph::from_drawn(size, drawn).unwrap();
    for policy in [Normalization::None, Normalization::CapturePrefixes] {
        let (core, mask) = policy.apply_drawn(size, drawn, 256).unwrap();
        assert_eq!(mask & drawn, drawn);
        let physical = Graph::from_drawn(size, mask).unwrap();
        assert_eq!(input.coins(), physical.coins() + core.captures);
        let left = physical.canonicalize(16_384);
        let right = core.key.graph().unwrap().canonicalize(16_384);
        assert!(left.complete && right.complete);
        assert_eq!(left.key, right.key, "{policy:?} at {drawn:x}");
        if policy == Normalization::None {
            assert_eq!(drawn, mask);
        }
    }
    let canonical = input.canonicalize(256);
    let actions = physical_actions(size, drawn, &canonical).unwrap();
    assert_eq!(actions.len(), input.moves().len());
    for (action, edge) in actions {
        let (expected, _) = canonical.key.graph().unwrap().play(action).unwrap();
        let actual = Graph::from_drawn(size, drawn | (1 << edge.index(size).unwrap())).unwrap();
        let expected = expected.canonicalize(16_384);
        let actual = actual.canonicalize(16_384);
        assert!(expected.complete && actual.complete);
        assert_eq!(actual.key, expected.key);
    }
}

#[test]
fn every_small_mask_retains_an_exact_physical_core_and_all_graph_actions() {
    let size = BoardSize::new(2).unwrap();
    for drawn in 0..=size.edge_mask() {
        check(size, drawn);
    }
}

#[test]
fn sampled_larger_cores_preserve_embedding_even_with_truncated_labeling() {
    let mut seed = 818u64;
    for side in 3..=5 {
        let size = BoardSize::new(side).unwrap();
        for _ in 0..128 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let drawn = seed & size.edge_mask();
            check(size, drawn);
            let (core, mask) = Normalization::CapturePrefixes
                .apply_drawn(size, drawn, 0)
                .unwrap();
            let physical = Graph::from_drawn(size, mask).unwrap().canonicalize(16_384);
            let key = core.key.graph().unwrap().canonicalize(16_384);
            assert!(physical.complete && key.complete);
            assert_eq!(physical.key, key.key);
            assert_eq!(core.branches, 0);
        }
    }
    let size = BoardSize::new(2).unwrap();
    assert!(Normalization::None.apply_drawn(size, 1 << 12, 256).is_err());
    assert!(
        physical_actions(
            size,
            1 << 12,
            &Graph::from_drawn(size, 0).unwrap().canonicalize(256)
        )
        .is_err()
    );
    assert!(
        physical_actions(
            size,
            0,
            &Graph::from_drawn(size, 1).unwrap().canonicalize(256)
        )
        .is_err()
    );
}
