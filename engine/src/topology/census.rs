//! Enumerate the graph quotient directly, rather than enumerating raw masks
//! and deduplicating them afterward. A complete small state space can be solved
//! by the same exact recurrence later used by an external-memory backend.
use super::{
    Graph, GraphKey, GraphMove,
    capture::{Normalization, Normalized},
};
use crate::Error;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct CensusLimits {
    pub states: usize,
    pub transitions: u64,
    pub canonical_branches: u64,
    pub time: Option<Duration>,
    pub cancel: Option<Arc<AtomicBool>>,
}
impl Default for CensusLimits {
    fn default() -> Self {
        Self {
            states: 10_000,
            transitions: 500_000,
            canonical_branches: 256,
            time: Some(Duration::from_secs(2)),
            cancel: None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CensusStop {
    Complete,
    StateBudget,
    TransitionBudget,
    CanonicalBudget,
    TimeLimit,
    Cancelled,
}
impl std::fmt::Display for CensusStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Complete => "complete",
            Self::StateBudget => "state_budget",
            Self::TransitionBudget => "transition_budget",
            Self::CanonicalBudget => "canonical_budget",
            Self::TimeLimit => "time_limit",
            Self::Cancelled => "cancelled",
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Transition {
    pub child: usize,
    pub captures: u8,
    pub prefix: u8,
    pub action: GraphMove,
}
impl Transition {
    fn gain(self) -> i16 {
        if self.captures > 0 {
            i16::from(self.captures + self.prefix)
        } else {
            -i16::from(self.prefix)
        }
    }
    fn value(self, child: i16) -> i16 {
        self.gain() + if self.captures > 0 { child } else { -child }
    }
}
#[derive(Debug)]
pub struct ReducedState {
    pub key: GraphKey,
    pub edges: u8,
    pub transitions: Vec<Transition>,
    pub expanded: bool,
}

pub struct ReducedSpace {
    root: Normalized,
    normalization: Normalization,
    prefix_captures: u64,
    states: Vec<ReducedState>,
    stopped: CensusStop,
    attempted_transitions: u64,
    canonical_branches: u64,
    labeling_limit: u64,
    elapsed: Duration,
}
impl ReducedSpace {
    pub fn enumerate(root: Graph, limits: CensusLimits) -> Self {
        Self::enumerate_with(root, Normalization::None, limits)
    }
    pub fn enumerate_with(root: Graph, normalization: Normalization, limits: CensusLimits) -> Self {
        let started = Instant::now();
        let early = interrupted(&limits, started)
            .or_else(|| (limits.states == 0).then_some(CensusStop::StateBudget));
        let canonical = if early.is_some() {
            Normalized::representative(root)
        } else {
            normalization.apply(root, limits.canonical_branches)
        };
        let mut space = Self {
            root: canonical,
            normalization,
            prefix_captures: u64::from(canonical.captures),
            states: Vec::new(),
            stopped: CensusStop::Complete,
            attempted_transitions: 0,
            canonical_branches: canonical.branches,
            labeling_limit: limits.canonical_branches,
            elapsed: Duration::ZERO,
        };
        let mut run = || {
            if let Some(stop) = early {
                space.stopped = stop;
                return;
            }
            if let Some(stop) = interrupted(&limits, started) {
                space.stopped = stop;
                return;
            }
            if limits.states == 0 {
                space.stopped = CensusStop::StateBudget;
                return;
            }
            if !canonical.complete {
                space.stopped = CensusStop::CanonicalBudget;
                return;
            }
            let mut index = HashMap::new();
            index.insert(canonical.key, 0usize);
            space.states.push(ReducedState {
                key: canonical.key,
                edges: canonical.key.graph().expect("normalized root").edge_count(),
                transitions: Vec::new(),
                expanded: false,
            });
            let mut cursor = 0;
            while cursor < space.states.len() {
                if let Some(stop) = interrupted(&limits, started) {
                    space.stopped = stop;
                    return;
                }
                let graph = space.states[cursor]
                    .key
                    .graph()
                    .expect("internally encoded graph");
                for action in graph.moves() {
                    if let Some(stop) = interrupted(&limits, started) {
                        space.stopped = stop;
                        return;
                    }
                    if space.attempted_transitions >= limits.transitions {
                        space.stopped = CensusStop::TransitionBudget;
                        return;
                    }
                    space.attempted_transitions += 1;
                    let (child, captures) = graph.play(action).expect("generated graph action");
                    let canonical = normalization.apply(child, limits.canonical_branches);
                    space.prefix_captures += u64::from(canonical.captures);
                    space.canonical_branches += canonical.branches;
                    if let Some(stop) = interrupted(&limits, started) {
                        space.stopped = stop;
                        return;
                    }
                    if !canonical.complete {
                        space.stopped = CensusStop::CanonicalBudget;
                        return;
                    }
                    let child_id = if let Some(id) = index.get(&canonical.key) {
                        *id
                    } else {
                        if space.states.len() >= limits.states {
                            space.stopped = CensusStop::StateBudget;
                            return;
                        }
                        let id = space.states.len();
                        index.insert(canonical.key, id);
                        space.states.push(ReducedState {
                            key: canonical.key,
                            edges: canonical
                                .key
                                .graph()
                                .expect("normalized child")
                                .edge_count(),
                            transitions: Vec::new(),
                            expanded: false,
                        });
                        id
                    };
                    let transition = Transition {
                        child: child_id,
                        captures,
                        prefix: canonical.captures,
                        action,
                    };
                    // The same core can arise after taking OR handing out
                    // boxes. Merge only identical score/turn transformations.
                    if !space.states[cursor].transitions.iter().any(|t| {
                        t.child == child_id
                            && (t.captures > 0) == (captures > 0)
                            && t.gain() == transition.gain()
                    }) {
                        space.states[cursor].transitions.push(transition);
                    }
                }
                space.states[cursor].expanded = true;
                cursor += 1;
            }
        };
        run();
        space.elapsed = started.elapsed();
        space
    }
    pub fn root(&self) -> Normalized {
        self.root
    }
    pub fn normalization(&self) -> Normalization {
        self.normalization
    }
    pub fn prefix_captures(&self) -> u64 {
        self.prefix_captures
    }
    pub fn states(&self) -> &[ReducedState] {
        &self.states
    }
    pub fn stopped(&self) -> CensusStop {
        self.stopped
    }
    pub fn complete(&self) -> bool {
        self.stopped == CensusStop::Complete
    }
    pub fn attempted_transitions(&self) -> u64 {
        self.attempted_transitions
    }
    pub fn stored_transitions(&self) -> usize {
        self.states.iter().map(|s| s.transitions.len()).sum()
    }
    pub fn canonical_branches(&self) -> u64 {
        self.canonical_branches
    }
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }
    pub fn layer_counts(&self) -> Vec<(u8, usize)> {
        let max = self.states.iter().map(|s| s.edges).max().unwrap_or(0);
        (0..=max)
            .map(|edges| {
                (
                    edges,
                    self.states.iter().filter(|s| s.edges == edges).count(),
                )
            })
            .collect()
    }

    /// A partial census is not a table of solved values. All quotient states
    /// and outgoing classes must have been expanded before this can succeed.
    pub fn solve(&self) -> Result<ReducedTable, Error> {
        self.solve_with_limits(CensusLimits {
            states: self.states.len(),
            transitions: self.stored_transitions() as u64,
            canonical_branches: self.labeling_limit,
            time: None,
            cancel: None,
        })
    }
    pub fn solve_with_limits(&self, limits: CensusLimits) -> Result<ReducedTable, Error> {
        if !self.complete() || self.states.is_empty() || self.states.iter().any(|s| !s.expanded) {
            return Err(Error("cannot solve an incomplete graph census".into()));
        }
        if self.states.len() > limits.states {
            return Err(Error("graph solve exceeds its state budget".into()));
        }
        let started = Instant::now();
        let mut transitions = 0;
        if let Some(reason) = interrupted(&limits, started) {
            return Err(Error(format!("graph solve stopped: {reason}")));
        }
        let mut order: Vec<_> = (0..self.states.len()).collect();
        order.sort_unstable_by_key(|&i| self.states[i].edges);
        let mut values = vec![0i16; self.states.len()];
        let mut best = vec![None; self.states.len()];
        for i in order {
            if let Some(reason) = interrupted(&limits, started) {
                return Err(Error(format!("graph solve stopped: {reason}")));
            }
            let state = &self.states[i];
            if state.edges == 0 {
                continue;
            }
            let mut value = i16::MIN;
            for transition in &state.transitions {
                if transitions >= limits.transitions {
                    return Err(Error("graph solve exceeds its transition budget".into()));
                }
                transitions += 1;
                if transitions % 256 == 0 {
                    if let Some(reason) = interrupted(&limits, started) {
                        return Err(Error(format!("graph solve stopped: {reason}")));
                    }
                }
                if self.states[transition.child].edges >= state.edges {
                    return Err(Error("reduced graph dependencies are not acyclic".into()));
                }
                let child = values[transition.child];
                let gain = transition.value(child);
                if gain > value {
                    value = gain;
                    best[i] = Some(transition.action);
                }
            }
            if !(-25..=25).contains(&value) {
                return Err(Error("invalid quotient game value".into()));
            }
            values[i] = value;
        }
        let mut entries: Vec<_> = self
            .states
            .iter()
            .enumerate()
            .map(|(i, s)| SolvedEntry {
                key: s.key,
                value: values[i],
                best: best[i],
            })
            .collect();
        entries.sort_unstable_by_key(|entry| entry.key);
        if let Some(reason) = interrupted(&limits, started) {
            return Err(Error(format!("graph solve stopped: {reason}")));
        }
        Ok(ReducedTable {
            entries,
            max_coins: self.root.coins,
            max_edges: self.states[0].edges,
            labeling_limit: self.labeling_limit,
            normalization: self.normalization,
        })
    }
}

pub(super) fn interrupted(limits: &CensusLimits, started: Instant) -> Option<CensusStop> {
    if limits
        .cancel
        .as_ref()
        .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    {
        Some(CensusStop::Cancelled)
    } else if limits.time.is_some_and(|limit| started.elapsed() >= limit) {
        Some(CensusStop::TimeLimit)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReducedValue {
    pub value: i16,
    pub best: Option<GraphMove>,
}
#[derive(Clone, Copy, Debug)]
pub struct GraphProbe {
    /// Future margin for the mover of the original input graph.
    pub value: i16,
    /// Action indexed in that original graph, after undoing all relabelings.
    pub best: Option<GraphMove>,
    pub canonical_key: GraphKey,
    pub prefix_captures: u8,
}
/// An exact graph-value source. Implementations must restore all capture score
/// offsets and return actions in input-graph order. Missing coverage is None;
/// invalid data is an error, never a heuristic or an exact cache hit.
pub trait ExactGraphSource: Send + Sync {
    fn max_probe_edges(&self) -> u8;
    fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>, Error>;
}
impl ExactGraphSource for ReducedTable {
    fn max_probe_edges(&self) -> u8 {
        self.max_probe_edges()
    }
    fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>, Error> {
        Ok(self.probe(graph))
    }
}
#[derive(Clone, Copy)]
pub(crate) struct SolvedEntry {
    pub key: GraphKey,
    pub value: i16,
    pub best: Option<GraphMove>,
}
/// Immutable, complete exact graph values; sorted full keys avoid hash aliases.
pub struct ReducedTable {
    pub(crate) entries: Vec<SolvedEntry>,
    pub(crate) max_coins: u8,
    pub(crate) max_edges: u8,
    pub(crate) labeling_limit: u64,
    pub(crate) normalization: Normalization,
}
impl ReducedTable {
    /// Union of two immutable exact tables under one normalization policy.
    /// Each operand already has complete dependencies; equal overlapping
    /// values preserve that proof in the union. Tied optimal actions retain
    /// the first table's choice. Neither input is mutated on a budget/error.
    pub fn merge(&self, other: &Self, limits: CensusLimits) -> Result<Self, Error> {
        if self.normalization != other.normalization {
            return Err(Error(
                "cannot merge different graph normalization policies".into(),
            ));
        }
        let started = Instant::now();
        let check = || -> Result<(), Error> {
            if let Some(reason) = interrupted(&limits, started) {
                Err(Error(format!("graph merge stopped: {reason}")))
            } else {
                Ok(())
            }
        };
        check()?;
        if self.labeling_limit.max(other.labeling_limit) > limits.canonical_branches {
            return Err(Error(
                "graph merge exceeds its canonicalization budget".into(),
            ));
        }
        let mut a = 0;
        let mut b = 0;
        let mut count = 0usize;
        while a < self.entries.len() || b < other.entries.len() {
            if count % 256 == 0 {
                check()?;
            }
            match (self.entries.get(a), other.entries.get(b)) {
                (Some(left), Some(right)) if left.key == right.key => {
                    if left.value != right.value {
                        return Err(Error("graph merge has conflicting exact values".into()));
                    }
                    a += 1;
                    b += 1;
                }
                (Some(left), Some(right)) if left.key < right.key => a += 1,
                (Some(_), Some(_)) => b += 1,
                (Some(_), None) => a += 1,
                (None, Some(_)) => b += 1,
                (None, None) => unreachable!(),
            }
            count += 1;
            if count > limits.states {
                return Err(Error("graph merge exceeds its state budget".into()));
            }
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|e| Error(format!("cannot allocate graph merge: {e}")))?;
        a = 0;
        b = 0;
        while a < self.entries.len() || b < other.entries.len() {
            if entries.len() % 256 == 0 {
                check()?;
            }
            let entry = match (self.entries.get(a), other.entries.get(b)) {
                (Some(left), Some(right)) if left.key == right.key => {
                    a += 1;
                    b += 1;
                    *left
                }
                (Some(left), Some(right)) if left.key < right.key => {
                    a += 1;
                    *left
                }
                (Some(_), Some(right)) => {
                    b += 1;
                    *right
                }
                (Some(left), None) => {
                    a += 1;
                    *left
                }
                (None, Some(right)) => {
                    b += 1;
                    *right
                }
                (None, None) => unreachable!(),
            };
            entries.push(entry);
        }
        check()?;
        Ok(Self {
            entries,
            max_coins: self.max_coins.max(other.max_coins),
            max_edges: self.max_edges.max(other.max_edges),
            labeling_limit: self.labeling_limit.max(other.labeling_limit),
            normalization: self.normalization,
        })
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn max_coins(&self) -> u8 {
        self.max_coins
    }
    pub fn max_edges(&self) -> u8 {
        self.max_edges
    }
    pub fn labeling_limit(&self) -> u64 {
        self.labeling_limit
    }
    pub fn normalization(&self) -> Normalization {
        self.normalization
    }
    pub fn max_probe_edges(&self) -> u8 {
        self.max_edges
            + if self.normalization == Normalization::None {
                0
            } else {
                25
            }
    }
    pub fn lookup(&self, key: GraphKey) -> Option<ReducedValue> {
        self.entries
            .binary_search_by_key(&key, |e| e.key)
            .ok()
            .map(|i| ReducedValue {
                value: self.entries[i].value,
                best: self.entries[i].best,
            })
    }
    pub fn probe(&self, graph: Graph) -> Option<GraphProbe> {
        if graph.edge_count() > self.max_probe_edges() {
            return None;
        }
        if (graph.coins() > self.max_coins || graph.edge_count() > self.max_edges)
            && (self.normalization == Normalization::None
                || super::capture::forced_move(graph).is_none())
        {
            return None;
        }
        let canonical = self.normalization.apply(graph, self.labeling_limit);
        if canonical.coins > self.max_coins
            || canonical.key.graph().ok()?.edge_count() > self.max_edges
        {
            return None;
        }
        if !canonical.complete {
            return None;
        }
        let value = self.lookup(canonical.key)?;
        let best = if let Some(first) = canonical.first {
            Some(first)
        } else {
            value.best.and_then(|action| canonical.map_action(action))
        };
        if graph.coins() != 0 && best.is_none() {
            return None;
        }
        Some(GraphProbe {
            value: value.value + i16::from(canonical.captures),
            best,
            canonical_key: canonical.key,
            prefix_captures: canonical.captures,
        })
    }
    pub fn verify(&self, limits: CensusLimits) -> Result<(), Error> {
        if self.entries.len() > limits.states {
            return Err(Error(
                "graph-table verification exceeds its state budget".into(),
            ));
        }
        if self.labeling_limit > limits.canonical_branches {
            return Err(Error(
                "graph table needs a larger canonicalization budget".into(),
            ));
        }
        let started = Instant::now();
        let mut transitions = 0;
        for entry in &self.entries {
            if let Some(reason) = interrupted(&limits, started) {
                return Err(Error(format!("graph table verification stopped: {reason}")));
            }
            let graph = entry.key.graph()?;
            let canonical = self.normalization.apply(graph, self.labeling_limit);
            if let Some(reason) = interrupted(&limits, started) {
                return Err(Error(format!("graph table verification stopped: {reason}")));
            }
            if !canonical.complete || canonical.key != entry.key || canonical.captures != 0 {
                return Err(Error("graph table contains a noncanonical key".into()));
            }
            let mut best = if graph.coins() == 0 { 0 } else { i16::MIN };
            let mut chosen = None;
            for action in graph.moves() {
                if transitions >= limits.transitions {
                    return Err(Error(
                        "graph verification transition budget exhausted".into(),
                    ));
                }
                transitions += 1;
                if let Some(reason) = interrupted(&limits, started) {
                    return Err(Error(format!("graph table verification stopped: {reason}")));
                }
                let (child, captures) = graph.play(action)?;
                let canonical = self.normalization.apply(child, self.labeling_limit);
                if !canonical.complete {
                    return Err(Error("graph child exceeds canonicalization budget".into()));
                }
                let value = self
                    .lookup(canonical.key)
                    .ok_or_else(|| Error("graph table is missing a required child".into()))?;
                let gain = if captures > 0 {
                    i16::from(captures + canonical.captures) + value.value
                } else {
                    -i16::from(canonical.captures) - value.value
                };
                best = best.max(gain);
                if Some(action) == entry.best {
                    chosen = Some(gain);
                }
            }
            if best != entry.value
                || (graph.coins() != 0 && chosen != Some(best))
                || (graph.coins() == 0 && entry.best.is_some())
            {
                return Err(Error(
                    "graph table Bellman value or recommended action is incorrect".into(),
                ));
            }
        }
        if let Some(reason) = interrupted(&limits, started) {
            return Err(Error(format!("graph table verification stopped: {reason}")));
        }
        Ok(())
    }
}
