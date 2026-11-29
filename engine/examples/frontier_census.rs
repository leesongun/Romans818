//! Measure a hypothetical perfect ending frontier on complete small DAGs.
//! Frontier scores come from the full small table: this is a reduction bound,
//! not a new persistent oracle or a full-board forecast. Sizes 4/5 are refused.
use shark_engine::{
    BoardSize,
    topology::{
        Graph,
        capture::Normalization,
        census::{CensusLimits, ReducedSpace, ReducedTable},
    },
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Frontier {
    Empty,
    LongClosed,
    Components,
}
impl Frontier {
    fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty-only",
            Self::LongClosed => "long-closed-endings",
            Self::Components => "all-degree-two-components",
        }
    }
    fn matches(self, graph: Graph) -> bool {
        if graph.coins() == 0 {
            return true;
        }
        if matches!(self, Self::Empty) {
            return false;
        }
        if (0..graph.coins()).any(|v| graph.degree(v).unwrap() > 2) {
            return false;
        }
        if matches!(self, Self::Components) {
            return true;
        }
        if (0..graph.coins()).any(|v| graph.degree(v) != Some(2)) {
            return false;
        }
        // Ground exits are endpoints, never connections between components.
        let mut links = [0u32; 25];
        for action in graph.moves() {
            if let Some(other) = action.other {
                links[usize::from(action.coin)] |= 1 << other;
                links[usize::from(other)] |= 1 << action.coin;
            }
        }
        let mut unseen = (1u32 << graph.coins()) - 1;
        while unseen != 0 {
            let mut pending = 1u32 << unseen.trailing_zeros();
            let (mut length, mut ground) = (0, 0);
            while pending != 0 {
                let at = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                if unseen & (1 << at) == 0 {
                    continue;
                }
                unseen &= !(1 << at);
                length += 1;
                ground += 2 - links[at].count_ones();
                pending |= links[at] & unseen;
            }
            if !matches!((ground, length), (2, 3..=25))
                && !(ground == 0 && length >= 4 && length % 2 == 0)
            {
                return false;
            }
        }
        true
    }
}

fn profile(space: &ReducedSpace, table: &ReducedTable, frontier: Frontier) -> String {
    let states = space.states();
    let mut seen = vec![false; states.len()];
    let mut pending = vec![0];
    seen[0] = true;
    let (mut frontier_rows, mut stored_transitions, mut legal_cuts) = (0u64, 0u64, 0u64);
    while let Some(i) = pending.pop() {
        let state = &states[i];
        let graph = state.key.graph().unwrap();
        if frontier.matches(graph) {
            frontier_rows += 1;
            continue;
        }
        stored_transitions += state.transitions.len() as u64;
        legal_cuts += graph.moves().len() as u64;
        for edge in &state.transitions {
            assert!(states[edge.child].edges < state.edges);
            if !seen[edge.child] {
                seen[edge.child] = true;
                pending.push(edge.child);
            }
        }
    }
    // Re-evaluate every retained internal row from the full table's boundary
    // values. This checks recurrence/closure, without claiming to construct an
    // independent ending solver: the boundary values are explicitly assumed.
    let mut order: Vec<_> = (0..states.len()).filter(|&i| seen[i]).collect();
    order.sort_unstable_by_key(|&i| states[i].edges);
    let mut values = vec![None; states.len()];
    for &i in &order {
        let state = &states[i];
        let expected = table.lookup(state.key).unwrap().value;
        let value = if frontier.matches(state.key.graph().unwrap()) {
            expected
        } else {
            state
                .transitions
                .iter()
                .map(|edge| {
                    let child = values[edge.child].expect("retained child must be closed");
                    if edge.captures > 0 {
                        i16::from(edge.captures + edge.prefix) + child
                    } else {
                        -i16::from(edge.prefix) - child
                    }
                })
                .max()
                .expect("nonfrontier graph must have a move")
        };
        assert_eq!(value, expected, "frontier recurrence changed a value");
        values[i] = Some(value);
    }
    let rows = order.len() as u64;
    let internal = rows - frontier_rows;
    if matches!(frontier, Frontier::Empty) {
        assert_eq!(rows, states.len() as u64);
        assert_eq!(legal_cuts, space.attempted_transitions());
    }
    let value = i16::from(space.root().captures) + values[0].unwrap();
    format!(
        "{{\"frontier\":\"{}\",\"materialized_rows\":{rows},\"internal_rows_if_frontier_values_are_virtual\":{internal},\"frontier_rows\":{frontier_rows},\"internal_stored_transitions\":{stored_transitions},\"internal_graph_actions\":{legal_cuts},\"root_value_with_assumed_boundary_values\":{value}}}",
        frontier.name()
    )
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut size = 3;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--size" => size = args.next().expect("missing size").parse().unwrap(),
            "--help" => {
                println!(
                    "frontier_census [--size 2|3]\nComplete bounded small graph DAG, compare perfect ending frontiers; refuses larger boards. Assumed boundary values come from the complete small table. No new production oracle or full-board estimate."
                );
                return;
            }
            _ => panic!("unknown option {arg}"),
        }
    }
    assert!(
        [2, 3].contains(&size),
        "this diagnostic permits only 2x2/3x3"
    );
    let size = BoardSize::new(size).unwrap();
    let started = Instant::now();
    let limits = CensusLimits {
        states: 100_000,
        transitions: 1_000_000,
        canonical_branches: 256,
        time: Some(Duration::from_secs(30)),
        cancel: None,
    };
    let space = ReducedSpace::enumerate_with(
        Graph::from_drawn(size, 0).unwrap(),
        Normalization::CapturePrefixes,
        limits.clone(),
    );
    assert!(
        space.complete(),
        "bounded small census stopped: {}",
        space.stopped()
    );
    let table = space.solve_with_limits(limits).unwrap();
    let profiles: Vec<_> = [Frontier::Empty, Frontier::LongClosed, Frontier::Components]
        .into_iter()
        .map(|f| profile(&space, &table, f))
        .collect();
    println!(
        "{{\"size\":{},\"normalization\":\"capture-prefixes\",\"full_rooted_rows\":{},\"full_stored_transitions\":{},\"full_attempted_graph_actions\":{},\"profiles\":[{}],\"elapsed_seconds\":{}}}",
        size.side(),
        space.states().len(),
        space.stored_transitions(),
        space.attempted_transitions(),
        profiles.join(","),
        started.elapsed().as_secs_f64()
    );
}
