use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher,
    topology::{
        self, Graph, GraphKey,
        census::{CensusLimits, CensusStop, ReducedSpace},
    },
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn unlimited() -> CensusLimits {
    CensusLimits {
        states: 10_000,
        transitions: 500_000,
        canonical_branches: 1000,
        time: None,
        cancel: None,
    }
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
fn minimax(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let mut best = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let v = minimax(child, memo);
        best = if p.player() == Player::Zero {
            best.max(v)
        } else {
            best.min(v)
        };
    }
    memo.insert(key, best);
    best
}

#[test]
fn direct_quotient_enumeration_covers_every_small_physical_state_and_solves_it() {
    let size = BoardSize::new(2).unwrap();
    let root = Graph::from_position(Position::new(size));
    let space = ReducedSpace::enumerate(root, unlimited());
    assert!(space.complete());
    assert!(space.states().len() < 300);
    assert!(space.stored_transitions() < space.attempted_transitions() as usize);
    let table = space.solve().unwrap();
    table.verify(unlimited()).unwrap();
    let mut keys = HashMap::<GraphKey, ()>::new();
    let mut reference = HashMap::new();
    for drawn in 0..=size.edge_mask() {
        let p = position(size, drawn);
        let probe = table
            .probe(Graph::from_position(p))
            .expect("quotient did not cover a reachable graph");
        keys.insert(probe.canonical_key, ());
        let projected = p.margin()
            + if p.player() == Player::Zero {
                probe.value
            } else {
                -probe.value
            };
        assert_eq!(projected, minimax(p, &mut reference));
        if let Some(action) = probe.best {
            let mv = topology::physical_action(p, action).unwrap();
            let mut next = p;
            next.play(mv).unwrap();
            assert_eq!(minimax(next, &mut reference), projected);
        } else {
            assert!(p.is_over());
        }
    }
    assert_eq!(
        keys.len(),
        table.len(),
        "direct census created an unreachable extra graph"
    );
}

#[test]
fn a_small_quotient_table_supplies_exact_leaves_on_a_5x5_board() {
    let small = BoardSize::new(2).unwrap();
    let space = ReducedSpace::enumerate(Graph::from_position(Position::new(small)), unlimited());
    let table = Arc::new(space.solve().unwrap());
    let size = BoardSize::FIVE;
    let mut search = Searcher::new(size, 0).unwrap().with_reduced_table(table);
    let mut reference = HashMap::new();
    for first in 0..60 {
        for second in first + 1..60 {
            let remaining = (1 << first) | (1 << second);
            let p = position(size, size.edge_mask() ^ remaining);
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
            assert_eq!(result.reduced_hits, 1);
            assert_eq!(result.nodes, 1);
            assert_eq!(result.projected_margin(p), minimax(p, &mut reference));
        }
    }
}

#[test]
fn incomplete_work_is_never_promoted_to_a_solved_table() {
    let root = Graph::from_position(Position::default());
    let cases = [
        (
            CensusLimits {
                states: 0,
                ..unlimited()
            },
            CensusStop::StateBudget,
        ),
        (
            CensusLimits {
                states: 1,
                ..unlimited()
            },
            CensusStop::StateBudget,
        ),
        (
            CensusLimits {
                transitions: 0,
                ..unlimited()
            },
            CensusStop::TransitionBudget,
        ),
        (
            CensusLimits {
                canonical_branches: 0,
                ..unlimited()
            },
            CensusStop::CanonicalBudget,
        ),
        (
            CensusLimits {
                time: Some(Duration::ZERO),
                ..unlimited()
            },
            CensusStop::TimeLimit,
        ),
        (
            CensusLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..unlimited()
            },
            CensusStop::Cancelled,
        ),
    ];
    for (limits, reason) in cases {
        let states = limits.states;
        let transitions = limits.transitions;
        let space = ReducedSpace::enumerate(root, limits);
        assert_eq!(space.stopped(), reason);
        assert!(!space.complete());
        assert!(space.solve().is_err());
        assert!(space.states().len() <= states);
        assert!(space.attempted_transitions() <= transitions);
    }
}
