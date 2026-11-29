use crate::chains;
use crate::evaluation::{self, Evaluation};
use crate::tablebase::Reader;
use crate::topology::census::{ExactGraphSource, ReducedTable};
use crate::topology::{self, Embedding, GraphKey};
use crate::{BoardSize, Error, Move, Player, Position};
use crate::{endgame, geometry::Geometry};
use std::{
    fmt,
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

mod bounds;
mod components;
use bounds::{Bound, Bounds};

#[derive(Clone, Debug)]
pub struct SearchLimits {
    pub time: Option<Duration>,
    pub nodes: Option<u64>,
    /// Maximum explicit board-search edge depth. Exact chain/component solvers
    /// can resolve longer games within the same node/time/cancellation limits.
    pub depth: u8,
    pub cancel: Option<Arc<AtomicBool>>,
}
impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            time: Some(Duration::from_secs(1)),
            nodes: Some(1_000_000),
            depth: 60,
            cancel: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Solved,
    TimeLimit,
    NodeLimit,
    DepthLimit,
    Cancelled,
    MemoryLimit,
    SimulationLimit,
}
impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Solved => "solved",
            Self::TimeLimit => "time_limit",
            Self::NodeLimit => "node_limit",
            Self::DepthLimit => "depth_limit",
            Self::Cancelled => "cancelled",
            Self::MemoryLimit => "memory_limit",
            Self::SimulationLimit => "simulation_limit",
        })
    }
}

/// Experimental root tie-breaking. Model outputs only order legal moves;
/// horizon values and proof provenance keep their normal search semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RootOrdering {
    #[default]
    Natural,
    Rounded,
    Fine,
}
impl fmt::Display for RootOrdering {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Natural => "natural",
            Self::Rounded => "rounded",
            Self::Fine => "fine",
        })
    }
}

pub(crate) fn checkpoint(
    nodes: &mut u64,
    limits: &SearchLimits,
    started: Instant,
) -> Result<(), StopReason> {
    if limits.nodes.is_some_and(|limit| *nodes >= limit) {
        return Err(StopReason::NodeLimit);
    }
    if limits
        .cancel
        .as_ref()
        .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    {
        return Err(StopReason::Cancelled);
    }
    if *nodes % 256 == 0 && limits.time.is_some_and(|limit| started.elapsed() >= limit) {
        return Err(StopReason::TimeLimit);
    }
    *nodes += 1;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Analysis {
    pub best_move: Option<Move>,
    /// Future box margin for the current player. A budgeted horizon score is
    /// an estimate; only `exact` certifies the complete-game value.
    pub value: i16,
    pub exact: bool,
    pub completed_depth: u8,
    pub stopped: StopReason,
    pub nodes: u64,
    pub table_hits: u64,
    pub endgame_hits: u64,
    pub tablebase_hits: u64,
    pub topology_nodes: u64,
    pub topology_hits: u64,
    pub topology_branches: u64,
    pub topology_truncated: u64,
    pub reduced_hits: u64,
    pub evaluation: Evaluation,
    pub heuristic_leaves: u64,
    pub quiescence_limit: u8,
    /// Nodes expanded past the explicit depth in tactical positions; included
    /// in `nodes`. Exact reductions have their separate counters below.
    pub quiescence_nodes: u64,
    pub center_ordering: bool,
    pub root_ordering: RootOrdering,
    /// Auxiliary root child predictions; included in `nodes`, never bounds.
    pub root_order_evaluations: u64,
    pub material_bounds: bool,
    pub material_cutoffs: u64,
    pub material_cache_hits: u64,
    pub corner_symmetry: bool,
    pub corner_pruned: u64,
    pub dual_bounds: bool,
    pub bound_merges: u64,
    pub dual_hits: u64,
    pub principal_variation_search: bool,
    /// Attempted narrow-window child searches; their visits count in `nodes`.
    pub scout_searches: u64,
    /// Improving scouts searched again with the original parent window.
    pub scout_researches: u64,
    pub chain_hits: u64,
    /// Abstract component visits; included in `nodes`.
    pub component_nodes: u64,
    /// Abstract component cache hits; included in `table_hits`.
    pub component_hits: u64,
    pub prefix_hits: u64,
    pub prefix_boxes: u64,
    pub playout_nodes: u64,
    pub simulations: u64,
    pub search_method: &'static str,
    pub elapsed: Duration,
    pub table_bytes: usize,
    pub principal_variation: Vec<Move>,
}
impl Analysis {
    pub fn projected_margin(&self, position: Position) -> i16 {
        position.margin()
            + if position.player() == Player::Zero {
                self.value
            } else {
                -self.value
            }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    key: u64,
    bounds: Bounds,
    best: u8,
}
impl Entry {
    const EMPTY: Self = Self {
        key: 0,
        bounds: Bounds::EMPTY,
        best: u8::MAX,
    };
}
struct Table {
    entries: Vec<Entry>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TopologyEntry {
    key: GraphKey,
    bounds: Bounds,
    best: u16,
}
impl TopologyEntry {
    const EMPTY: Self = Self {
        key: GraphKey([0; 6]),
        bounds: Bounds::EMPTY,
        best: u16::MAX,
    };
}
struct TopologyTable {
    entries: Vec<TopologyEntry>,
}
impl TopologyTable {
    fn new(bytes: usize) -> Result<Self, Error> {
        let possible = bytes / size_of::<TopologyEntry>();
        let count = if possible == 0 {
            0
        } else {
            1usize << (usize::BITS - 1 - possible.leading_zeros())
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|e| Error(format!("cannot allocate topology table: {e}")))?;
        entries.resize(count, TopologyEntry::EMPTY);
        Ok(Self { entries })
    }
    fn slot(&self, key: GraphKey) -> usize {
        let hash = key
            .words()
            .iter()
            .fold(0x9e37_79b9_7f4a_7c15u64, |state, word| {
                (state ^ word)
                    .rotate_left(17)
                    .wrapping_mul(0xbf58_476d_1ce4_e5b9)
            });
        (hash ^ (hash >> 32)) as usize & (self.entries.len() - 1)
    }
    fn get(&self, key: GraphKey) -> Option<TopologyEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let entry = self.entries[self.slot(key)];
        (!entry.bounds.empty() && entry.key == key).then_some(entry)
    }
    fn put(&mut self, mut entry: TopologyEntry, dual: bool) -> Result<bool, Error> {
        let mut merged = false;
        if !self.entries.is_empty() {
            let slot = self.slot(entry.key);
            let old = self.entries[slot];
            if dual && old.bounds.full() && entry.bounds.full() && old.key == entry.key {
                let join = old
                    .bounds
                    .join(entry.bounds)
                    .map_err(|_| Error("conflicting proven topology-cache bounds".into()))?;
                entry.bounds = join.bounds;
                if join.use_old_best {
                    entry.best = old.best;
                }
                merged = join.merged;
            }
            self.entries[slot] = entry;
        }
        Ok(merged)
    }
    fn bytes(&self) -> usize {
        self.entries.len() * size_of::<TopologyEntry>()
    }
}

enum CacheDescriptor {
    Geometric { key: u64, transform: u8 },
    Topology { key: GraphKey, boxes: [u8; 25] },
}
#[derive(Clone, Copy)]
struct Cached {
    bounds: Bounds,
    best: Option<u8>,
}
impl Table {
    fn new(bytes: usize) -> Result<Self, Error> {
        let possible = bytes / size_of::<Entry>();
        let count = if possible == 0 {
            0
        } else {
            1usize << (usize::BITS - 1 - possible.leading_zeros())
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|e| Error(format!("cannot allocate search table: {e}")))?;
        entries.resize(count, Entry::EMPTY);
        Ok(Self { entries })
    }
    fn slot(&self, key: u64) -> usize {
        let mixed = (key ^ (key >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) as usize & (self.entries.len() - 1)
    }
    fn get(&self, key: u64) -> Option<Entry> {
        if self.entries.is_empty() {
            return None;
        }
        let entry = self.entries[self.slot(key)];
        (!entry.bounds.empty() && entry.key == key).then_some(entry)
    }
    fn put(&mut self, mut entry: Entry, dual: bool) -> Result<bool, Error> {
        let mut merged = false;
        if !self.entries.is_empty() {
            let slot = self.slot(entry.key);
            let old = self.entries[slot];
            if dual && old.bounds.full() && entry.bounds.full() && old.key == entry.key {
                let join = old
                    .bounds
                    .join(entry.bounds)
                    .map_err(|_| Error("conflicting proven search-cache bounds".into()))?;
                entry.bounds = join.bounds;
                if join.use_old_best {
                    entry.best = old.best;
                }
                merged = join.merged;
            }
            self.entries[slot] = entry;
        }
        Ok(merged)
    }
    fn bytes(&self) -> usize {
        self.entries.len() * size_of::<Entry>()
    }
}

#[derive(Clone, Copy)]
struct Node {
    score: i16,
    best: Option<u8>,
    full: bool,
}

/// Mover-independent kernel state. Captures update the remaining-box count
/// alongside the drawn-edge, threat and junction masks.
#[derive(Clone, Copy)]
struct State {
    drawn: u64,
    threats: u32,
    junctions: u32,
    coins: u8,
}

#[derive(Clone, Copy)]
struct Depth {
    main: u8,
    tactical: u8,
}
impl Depth {
    fn key(self) -> u16 {
        (u16::from(self.main) << 6) | u16::from(self.tactical)
    }
    fn child(self) -> Self {
        if self.main > 0 {
            Self {
                main: self.main - 1,
                ..self
            }
        } else {
            debug_assert!(self.tactical > 0);
            Self {
                main: 0,
                tactical: self.tactical - 1,
            }
        }
    }
}
#[derive(Debug)]
enum Abort {
    Limit(StopReason),
    Data(Error),
}
#[derive(Clone, Copy)]
struct Candidate {
    edge: u8,
    captures: u8,
    threats: u32,
    junctions: u32,
    rank: i32,
}
impl Candidate {
    const EMPTY: Self = Self {
        edge: 0,
        captures: 0,
        threats: 0,
        junctions: 0,
        rank: 0,
    };
}

/// One reusable, bounded-memory searcher per board size. No mutable globals;
/// separate instances can safely analyze unrelated games concurrently.
pub struct Searcher {
    geometry: Geometry,
    table: Table,
    limits: SearchLimits,
    started: Instant,
    nodes: u64,
    table_hits: u64,
    endgame_hits: u64,
    tablebase_hits: u64,
    tablebase: Option<Reader>,
    topology: TopologyTable,
    table_budget: usize,
    topology_remaining: u8,
    topology_branch_limit: u64,
    topology_nodes: u64,
    topology_hits: u64,
    topology_branches: u64,
    topology_truncated: u64,
    reduced: Option<Arc<dyn ExactGraphSource>>,
    reduced_hits: u64,
    evaluation: Evaluation,
    heuristic_leaves: u64,
    quiescence_limit: u8,
    quiescence_nodes: u64,
    center_ordering: bool,
    root_ordering: RootOrdering,
    root_drawn: u64,
    root_prepared: bool,
    root_preferences: [i16; 60],
    root_order_evaluations: u64,
    material_bounds: bool,
    material_cutoffs: u64,
    material_cache_hits: u64,
    corner_symmetry: bool,
    corner_pruned: u64,
    dual_bounds: bool,
    bound_merges: u64,
    dual_hits: u64,
    principal_variation_search: bool,
    scout_searches: u64,
    scout_researches: u64,
    chain_reduction: bool,
    capture_oracle: bool,
    capture_prefixes: bool,
    component_oracle: bool,
    component_nodes: u64,
    component_hits: u64,
    prefix_hits: u64,
    prefix_boxes: u64,
    chain_hits: u64,
    playout_nodes: u64,
}

impl Searcher {
    pub fn new(size: BoardSize, table_bytes: usize) -> Result<Self, Error> {
        Ok(Self {
            geometry: Geometry::new(size),
            table: Table::new(table_bytes)?,
            limits: SearchLimits::default(),
            started: Instant::now(),
            nodes: 0,
            table_hits: 0,
            endgame_hits: 0,
            tablebase_hits: 0,
            tablebase: None,
            topology: TopologyTable::new(0)?,
            table_budget: table_bytes,
            topology_remaining: 0,
            topology_branch_limit: 256,
            topology_nodes: 0,
            topology_hits: 0,
            topology_branches: 0,
            topology_truncated: 0,
            reduced: None,
            reduced_hits: 0,
            evaluation: Evaluation::Neutral,
            heuristic_leaves: 0,
            quiescence_limit: 0,
            quiescence_nodes: 0,
            center_ordering: false,
            root_ordering: RootOrdering::Natural,
            root_drawn: 0,
            root_prepared: false,
            root_preferences: [0; 60],
            root_order_evaluations: 0,
            material_bounds: true,
            material_cutoffs: 0,
            material_cache_hits: 0,
            corner_symmetry: true,
            corner_pruned: 0,
            dual_bounds: true,
            bound_merges: 0,
            dual_hits: 0,
            principal_variation_search: true,
            scout_searches: 0,
            scout_researches: 0,
            chain_reduction: false,
            capture_oracle: true,
            capture_prefixes: true,
            component_oracle: true,
            component_nodes: 0,
            component_hits: 0,
            prefix_hits: 0,
            prefix_boxes: 0,
            chain_hits: 0,
            playout_nodes: 0,
        })
    }

    /// Use topology identities at/below this remaining-edge count. Zero keeps
    /// the full cache budget for geometric keys. Both caches together stay
    /// within the requested byte budget.
    pub fn with_topology_limit(mut self, remaining: u8) -> Result<Self, Error> {
        if remaining > 60 {
            return Err(Error(
                "topology threshold must be between 0 and 60 edges".into(),
            ));
        }
        if remaining == self.topology_remaining {
            return Ok(self);
        }
        if (remaining == 0) != (self.topology_remaining == 0) {
            self.table = Table::new(0)?;
            self.topology = TopologyTable::new(0)?;
            let geometric = if remaining == 0 {
                self.table_budget
            } else {
                self.table_budget / 2
            };
            self.table = Table::new(geometric)?;
            self.topology = TopologyTable::new(self.table_budget - geometric)?;
        }
        self.topology_remaining = remaining;
        Ok(self)
    }
    pub fn with_topology_branches(mut self, limit: u64) -> Self {
        self.topology_branch_limit = limit;
        self
    }
    /// Exact graph values are independent of the original board's embedding
    /// and size, so a small reduced table can supply leaves on larger boards.
    pub fn with_reduced_table(mut self, table: Arc<ReducedTable>) -> Self {
        self.reduced = Some(table);
        self
    }
    /// Use an independently verified external source without coupling the
    /// rules/search library to a particular database implementation.
    pub fn with_graph_source(mut self, source: Arc<dyn ExactGraphSource>) -> Self {
        self.reduced = Some(source);
        self
    }

    pub fn with_evaluation(mut self, evaluation: Evaluation) -> Self {
        self.evaluation = evaluation;
        self
    }

    /// Extend horizons with available captures or no safe move. Every legal
    /// action is retained, including handouts and sacrifices. This is a search
    /// extension, not a proof that a selected capture policy is optimal.
    pub fn with_quiescence_limit(mut self, plies: u8) -> Result<Self, Error> {
        if plies > 60 {
            return Err(Error(
                "quiescence limit must be between 0 and 60 plies".into(),
            ));
        }
        self.quiescence_limit = plies;
        Ok(self)
    }

    /// Order captures first, then safe moves from the centre outwards, then
    /// sacrifices. This changes exploration order only; no action is removed.
    pub fn with_center_ordering(mut self, enabled: bool) -> Self {
        self.center_ordering = enabled;
        self
    }

    /// Experimental calibrated tie-breaking at an unresolved quiet root.
    /// Predictions only order moves; each probe consumes the normal budget.
    pub fn with_root_ordering(mut self, mode: RootOrdering) -> Self {
        self.root_ordering = mode;
        self
    }

    /// Fold the independent external-edge swap at each corner into geometric
    /// cache keys and omit duplicate cuts when both edges are available.
    /// Enabled by default; disabling permits controlled comparisons.
    pub fn with_corner_symmetry(mut self, enabled: bool) -> Self {
        self.corner_symmetry = enabled;
        self
    }

    /// Retain intersecting full-game lower and upper bounds in one cache row.
    /// Heuristic reports remain single and never participate in a proof join.
    /// Enabled by default; disabling preserves single-report replacement.
    pub fn with_dual_bounds(mut self, enabled: bool) -> Self {
        self.dual_bounds = enabled;
        self
    }

    /// Search later children with a one-point window, then re-search an
    /// improving child before accepting a value inside the original window.
    /// All actions and capture/extra-turn semantics are retained. A heuristic
    /// horizon remains an estimate regardless of the search window.
    pub fn with_principal_variation_search(mut self, enabled: bool) -> Self {
        self.principal_variation_search = enabled;
        self
    }

    /// Certify a value when a proved improving move wins every remaining box.
    /// Estimated values and upper-bound-only child reports cannot trigger it.
    pub fn with_material_bounds(mut self, enabled: bool) -> Self {
        self.material_bounds = enabled;
        self
    }

    pub fn with_chain_reduction(mut self, enabled: bool) -> Self {
        self.chain_reduction = enabled;
        self
    }

    pub fn with_capture_oracle(mut self, enabled: bool) -> Self {
        self.capture_oracle = enabled;
        self
    }
    /// Exact optimal capture prefixes, enabled by default. The last two/four
    /// boxes remain available for the control decision. Disabling is useful
    /// for comparisons against plain alpha-beta search.
    pub fn with_capture_prefixes(mut self, enabled: bool) -> Self {
        self.capture_prefixes = enabled;
        self
    }

    /// Exact search of degree-two component positions, including short chains
    /// and every control-changing cut. Enabled by default; uses the same
    /// node/time/table budgets. Disable for controlled comparisons.
    pub fn with_component_oracle(mut self, enabled: bool) -> Self {
        self.component_oracle = enabled;
        self
    }

    pub fn with_tablebase(mut self, reader: Reader) -> Result<Self, Error> {
        if reader.database().size() != self.geometry.size {
            return Err(Error("tablebase board size does not match searcher".into()));
        }
        self.tablebase = Some(reader);
        Ok(self)
    }

    pub fn analyze(&mut self, position: Position, limits: SearchLimits) -> Result<Analysis, Error> {
        if position.size() != self.geometry.size {
            return Err(Error("searcher board size does not match position".into()));
        }
        if let Some(reader) = &mut self.tablebase {
            reader.refresh()?;
        }
        // Only proven full-game bounds survive a new root. Horizon values are
        // local to one iterative-deepening analysis, while full values depend
        // solely on drawn edges and remain valid across scores and players.
        for entry in &mut self.table.entries {
            if !entry.bounds.full() {
                *entry = Entry::EMPTY;
            }
        }
        for entry in &mut self.topology.entries {
            if !entry.bounds.full() {
                *entry = TopologyEntry::EMPTY;
            }
        }
        self.limits = limits;
        self.started = Instant::now();
        self.nodes = 0;
        self.table_hits = 0;
        self.endgame_hits = 0;
        self.tablebase_hits = 0;
        self.topology_nodes = 0;
        self.topology_hits = 0;
        self.topology_branches = 0;
        self.topology_truncated = 0;
        self.reduced_hits = 0;
        self.heuristic_leaves = 0;
        self.quiescence_nodes = 0;
        self.corner_pruned = 0;
        self.bound_merges = 0;
        self.dual_hits = 0;
        self.scout_searches = 0;
        self.scout_researches = 0;
        self.chain_hits = 0;
        self.component_nodes = 0;
        self.component_hits = 0;
        self.prefix_hits = 0;
        self.prefix_boxes = 0;
        self.playout_nodes = 0;
        self.root_drawn = position.drawn();
        self.root_prepared = false;
        self.root_preferences.fill(0);
        self.root_order_evaluations = 0;
        self.material_cutoffs = 0;
        self.material_cache_hits = 0;
        let mut candidates = [Candidate::EMPTY; 60];
        let threats = self.geometry.threats(position.drawn());
        let junctions = self.geometry.junctions(position.drawn());
        let state = State {
            drawn: position.drawn(),
            threats,
            junctions,
            coins: position.size().box_count() - position.completed_boxes(),
        };
        let count = self.order(position.drawn(), threats, junctions, None, &mut candidates);
        let mut best = candidates[..count].first().map(|c| c.edge);
        let mut value = 0;
        let mut exact = position.is_over();
        let mut completed_depth = 0;
        let mut stopped = if exact {
            StopReason::Solved
        } else {
            StopReason::DepthLimit
        };
        if !exact {
            let max_depth = self.limits.depth.min(position.remaining_edges());
            for depth in 0..=max_depth {
                let budget = Depth {
                    main: depth,
                    tactical: self.quiescence_limit,
                };
                match self.node(state, budget, -26, 26) {
                    Ok(result) => {
                        value = result.score;
                        best = result.best.or(best);
                        completed_depth = depth;
                        if result.full {
                            exact = true;
                            stopped = StopReason::Solved;
                            break;
                        }
                    }
                    Err(Abort::Limit(reason)) => {
                        stopped = reason;
                        break;
                    }
                    Err(Abort::Data(error)) => return Err(error),
                }
            }
        }
        let best_move = best.map(|e| self.geometry.moves[e as usize]);
        let principal_variation = self.variation(position.drawn(), best, completed_depth.max(1));
        Ok(Analysis {
            best_move,
            value,
            exact,
            completed_depth,
            stopped,
            nodes: self.nodes,
            table_hits: self.table_hits,
            endgame_hits: self.endgame_hits,
            tablebase_hits: self.tablebase_hits,
            topology_nodes: self.topology_nodes,
            topology_hits: self.topology_hits,
            topology_branches: self.topology_branches,
            topology_truncated: self.topology_truncated,
            reduced_hits: self.reduced_hits,
            evaluation: self.evaluation,
            heuristic_leaves: self.heuristic_leaves,
            quiescence_limit: self.quiescence_limit,
            quiescence_nodes: self.quiescence_nodes,
            center_ordering: self.center_ordering,
            root_ordering: self.root_ordering,
            root_order_evaluations: self.root_order_evaluations,
            material_bounds: self.material_bounds,
            material_cutoffs: self.material_cutoffs,
            material_cache_hits: self.material_cache_hits,
            corner_symmetry: self.corner_symmetry,
            corner_pruned: self.corner_pruned,
            dual_bounds: self.dual_bounds,
            bound_merges: self.bound_merges,
            dual_hits: self.dual_hits,
            principal_variation_search: self.principal_variation_search,
            scout_searches: self.scout_searches,
            scout_researches: self.scout_researches,
            chain_hits: self.chain_hits,
            component_nodes: self.component_nodes,
            component_hits: self.component_hits,
            prefix_hits: self.prefix_hits,
            prefix_boxes: self.prefix_boxes,
            playout_nodes: self.playout_nodes,
            simulations: 0,
            search_method: "alpha-beta",
            elapsed: self.started.elapsed(),
            table_bytes: self.table.bytes() + self.topology.bytes(),
            principal_variation,
        })
    }

    fn checkpoint(&mut self) -> Result<(), StopReason> {
        checkpoint(&mut self.nodes, &self.limits, self.started)
    }

    fn node(
        &mut self,
        state: State,
        depth: Depth,
        mut alpha: i16,
        mut beta: i16,
    ) -> Result<Node, Abort> {
        self.checkpoint().map_err(Abort::Limit)?;
        let State {
            drawn,
            threats,
            junctions,
            coins,
        } = state;
        debug_assert_eq!(
            usize::from(coins),
            self.geometry.boxes[..usize::from(self.geometry.size.box_count())]
                .iter()
                .filter(|&&edges| edges & !drawn != 0)
                .count()
        );
        if drawn == self.geometry.all {
            return Ok(Node {
                score: 0,
                best: None,
                full: true,
            });
        }
        if let Some(reader) = &mut self.tablebase {
            if let Some(probe) = reader.probe(drawn).map_err(Abort::Data)? {
                self.tablebase_hits += 1;
                return Ok(Node {
                    score: probe.value,
                    best: probe
                        .best_move
                        .map(|mv| mv.index(self.geometry.size).expect("tablebase move")),
                    full: true,
                });
            }
        }
        if let Some(table) = &self.reduced {
            if (self.geometry.all & !drawn).count_ones() <= u32::from(table.max_probe_edges()) {
                let embedding = Embedding::new(&self.geometry, drawn);
                if let Some(value) = table.probe(embedding.graph).map_err(Abort::Data)? {
                    if value.prefix_captures > 0 {
                        self.prefix_hits += 1;
                        self.prefix_boxes += u64::from(value.prefix_captures);
                    }
                    let best = if let Some(action) = value.best {
                        Some(
                            topology::decode_move(
                                &self.geometry,
                                drawn,
                                action.code(),
                                &embedding.boxes,
                            )
                            .ok_or_else(|| {
                                Abort::Data(Error(
                                    "reduced-table action has no physical realization".into(),
                                ))
                            })?,
                        )
                    } else {
                        None
                    };
                    self.reduced_hits += 1;
                    return Ok(Node {
                        score: value.value,
                        best,
                        full: true,
                    });
                }
            }
        }
        if let Some(ending) = (junctions == 0 && (!self.chain_reduction || threats == 0))
            .then(|| endgame::solve(&self.geometry, drawn))
            .flatten()
        {
            self.endgame_hits += 1;
            return Ok(Node {
                score: ending.value,
                best: Some(
                    ending
                        .best_move
                        .index(self.geometry.size)
                        .expect("endgame move"),
                ),
                full: true,
            });
        }
        if self.capture_oracle && threats != 0 && junctions == 0 {
            if let Some(ending) = endgame::solve_opened(&self.geometry, drawn) {
                self.chain_hits += 1;
                return Ok(Node {
                    score: ending.value,
                    best: Some(
                        ending
                            .best_move
                            .index(self.geometry.size)
                            .expect("opened endgame move"),
                    ),
                    full: true,
                });
            }
        }
        if self.capture_prefixes && threats != 0 {
            if let Some(prefix) = chains::prefix(&self.geometry, drawn) {
                self.prefix_hits += 1;
                self.prefix_boxes += u64::from(prefix.captures);
                let gain = i16::from(prefix.captures);
                let child = self.node(
                    State {
                        drawn: prefix.drawn,
                        threats: prefix.threats,
                        junctions: prefix.junctions,
                        coins: coins - prefix.captures,
                    },
                    depth,
                    alpha - gain,
                    beta - gain,
                )?;
                return Ok(Node {
                    score: gain + child.score,
                    best: Some(prefix.first),
                    full: child.full,
                });
            }
        }
        if self.chain_reduction && threats != 0 {
            if let Some(chain) = chains::find(&self.geometry, drawn) {
                self.chain_hits += 1;
                // Both policies reach exactly the same residual graph. A
                // full window is required because the better policy can be
                // increasing OR decreasing in the residual game's value.
                let n = i16::from(chain.boxes);
                let (lo, hi) = if chain.handout.is_some() {
                    (-26, 26)
                } else {
                    (alpha - n, beta - n)
                };
                let rest = self.node(
                    State {
                        drawn: drawn | chain.edges,
                        threats: threats & !chain.coins,
                        junctions,
                        coins: coins - chain.boxes,
                    },
                    depth,
                    lo,
                    hi,
                )?;
                let take = i16::from(chain.boxes) + rest.score;
                let offer = chain
                    .handout
                    .map(|k| i16::from(chain.boxes) - 2 * i16::from(k) - rest.score);
                let keep = offer.is_some_and(|value| value > take);
                return Ok(Node {
                    score: if keep {
                        offer.expect("available handout")
                    } else {
                        take
                    },
                    best: Some(if keep {
                        chain.offer.unwrap_or(chain.capture)
                    } else {
                        chain.capture
                    }),
                    full: rest.full,
                });
            }
        }
        if self.component_oracle && junctions == 0 {
            if let Some(ending) = self.component_ending(drawn, coins, alpha, beta)? {
                return Ok(ending);
            }
        }
        let extended = depth.main == 0
            && depth.tactical > 0
            && (threats != 0 || !self.geometry.has_safe(drawn, junctions));
        if depth.main == 0 && !extended {
            self.heuristic_leaves += 1;
            let nodes = &mut self.nodes;
            let playout_nodes = &mut self.playout_nodes;
            let limits = &self.limits;
            let started = self.started;
            // Playout seeds/policies depend on physical labels. Evaluate a
            // common representative when corner-equivalent cache keys merge.
            let eval_drawn = if self.corner_symmetry && self.evaluation == Evaluation::Playout {
                self.geometry.canonical_corners(drawn).0
            } else {
                drawn
            };
            let score = evaluation::estimate(&self.geometry, eval_drawn, self.evaluation, || {
                checkpoint(nodes, limits, started)?;
                *playout_nodes += 1;
                Ok(())
            })
            .map_err(Abort::Limit)?;
            return Ok(Node {
                score,
                best: None,
                full: false,
            });
        }

        let (descriptor, branches, complete) = self.cache_descriptor(drawn);
        if matches!(descriptor, CacheDescriptor::Topology { .. }) {
            self.topology_nodes += 1;
            self.topology_branches += branches;
            if !complete {
                self.topology_truncated += 1;
            }
            if self
                .limits
                .cancel
                .as_ref()
                .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
            {
                return Err(Abort::Limit(StopReason::Cancelled));
            }
            if self
                .limits
                .time
                .is_some_and(|limit| self.started.elapsed() >= limit)
            {
                return Err(Abort::Limit(StopReason::TimeLimit));
            }
        }
        let mut preferred = None;
        let mut full = true;
        if let Some(entry) = self.cached(drawn, &descriptor) {
            self.table_hits += 1;
            if matches!(descriptor, CacheDescriptor::Topology { .. }) {
                self.topology_hits += 1;
            }
            preferred = entry.best;
            let bounds = entry.bounds;
            if self.material_bounds
                && bounds.kind() != Bound::Exact
                && bounds.full()
                && bounds.lower() == Some(i16::from(coins))
            {
                if let Some(best) = preferred {
                    return self.material_win(&descriptor, depth, coins, best, true);
                }
            }
            if bounds.full() || bounds.depth() >= depth.key() {
                self.dual_hits += u64::from(bounds.dual());
                match bounds.kind() {
                    Bound::Exact => {
                        return Ok(Node {
                            score: bounds.score(),
                            best: preferred,
                            full: bounds.full(),
                        });
                    }
                    Bound::Lower if bounds.score() > alpha => {
                        alpha = bounds.score();
                        full &= bounds.full();
                    }
                    Bound::Upper if bounds.score() < beta => {
                        beta = bounds.score();
                        full &= bounds.full();
                    }
                    Bound::Interval => {
                        let lo = bounds.score();
                        let hi = bounds.upper().expect("interval upper bound");
                        if lo >= beta {
                            return Ok(Node {
                                score: lo,
                                best: preferred,
                                full: true,
                            });
                        }
                        if hi <= alpha {
                            return Ok(Node {
                                score: hi,
                                best: preferred,
                                full: true,
                            });
                        }
                        alpha = alpha.max(lo);
                        beta = beta.min(hi);
                    }
                    _ => {}
                }
                if alpha >= beta {
                    return Ok(Node {
                        score: bounds.score(),
                        best: preferred,
                        full,
                    });
                }
            }
        }
        let (original_alpha, original_beta) = (alpha, beta);
        self.quiescence_nodes += u64::from(extended);
        if self.root_ordering != RootOrdering::Natural
            && drawn == self.root_drawn
            && !self.root_prepared
        {
            self.prepare_root_order(drawn, threats, junctions)?;
        }
        let mut candidates = [Candidate::EMPTY; 60];
        let count = self.order(drawn, threats, junctions, preferred, &mut candidates);
        self.corner_pruned += u64::from((self.geometry.all & !drawn).count_ones()) - count as u64;
        let mut best_score = i16::MIN;
        let mut best = None;
        for candidate in &candidates[..count] {
            let scout = self.principal_variation_search && best.is_some() && beta > alpha + 1;
            self.scout_searches += u64::from(scout);
            let window = if scout { alpha + 1 } else { beta };
            let (mut score, mut child_full) =
                self.child_score(state, candidate, depth, alpha, window)?;
            let max_win =
                self.material_bounds && child_full && score == i16::from(coins) && score > alpha;
            if scout && score > alpha && score < beta && !max_win {
                self.scout_researches += 1;
                (score, child_full) = self.child_score(state, candidate, depth, alpha, beta)?;
            }
            if self.material_bounds && child_full && score == i16::from(coins) && score > alpha {
                return self.material_win(&descriptor, depth, coins, candidate.edge, false);
            }
            full &= child_full;
            if score > best_score {
                best_score = score;
                best = Some(candidate.edge);
            }
            alpha = alpha.max(best_score);
            if alpha >= beta {
                break;
            }
        }
        let bound = if best_score <= original_alpha {
            Bound::Upper
        } else if best_score >= original_beta {
            Bound::Lower
        } else {
            Bound::Exact
        };
        self.store(
            &descriptor,
            Cached {
                bounds: Bounds::new(best_score, depth.key(), bound, full),
                best,
            },
        )?;
        Ok(Node {
            score: best_score,
            best,
            full,
        })
    }

    fn material_win(
        &mut self,
        descriptor: &CacheDescriptor,
        depth: Depth,
        coins: u8,
        best: u8,
        cached: bool,
    ) -> Result<Node, Abort> {
        self.material_cutoffs += 1;
        self.material_cache_hits += u64::from(cached);
        let score = i16::from(coins);
        self.store(
            descriptor,
            Cached {
                bounds: Bounds::new(score, depth.key(), Bound::Exact, true),
                best: Some(best),
            },
        )?;
        Ok(Node {
            score,
            best: Some(best),
            full: true,
        })
    }

    /// Return a child value in its parent's perspective. Captures keep the
    /// player and shift the window; other cuts negate and reverse the window.
    fn child_score(
        &mut self,
        state: State,
        candidate: &Candidate,
        depth: Depth,
        alpha: i16,
        beta: i16,
    ) -> Result<(i16, bool), Abort> {
        let child_edges = state.drawn | (1 << candidate.edge);
        let captures = i16::from(candidate.captures);
        let (lo, hi) = if captures > 0 {
            (alpha - captures, beta - captures)
        } else {
            (-beta, -alpha)
        };
        let child = self.node(
            State {
                drawn: child_edges,
                threats: candidate.threats,
                junctions: candidate.junctions,
                coins: state.coins - candidate.captures,
            },
            depth.child(),
            lo,
            hi,
        )?;
        let score = if captures > 0 {
            captures + child.score
        } else {
            -child.score
        };
        Ok((score, child.full))
    }

    fn cache_descriptor(&self, drawn: u64) -> (CacheDescriptor, u64, bool) {
        let remaining = (self.geometry.all & !drawn).count_ones();
        if !self.topology.entries.is_empty()
            && self.topology_remaining > 0
            && remaining <= u32::from(self.topology_remaining)
        {
            let embedding = Embedding::new(&self.geometry, drawn);
            let canonical = embedding.graph.canonicalize(self.topology_branch_limit);
            return (
                CacheDescriptor::Topology {
                    key: canonical.key,
                    boxes: embedding.canonical_boxes(&canonical),
                },
                canonical.branches,
                canonical.complete,
            );
        }
        let (key, transform) = if self.corner_symmetry {
            self.geometry.canonical_corners(drawn)
        } else {
            let (key, symmetry) = self.geometry.canonical(drawn);
            (key, symmetry as u8)
        };
        (CacheDescriptor::Geometric { key, transform }, 0, true)
    }
    fn cached(&self, drawn: u64, descriptor: &CacheDescriptor) -> Option<Cached> {
        let entry = match descriptor {
            CacheDescriptor::Geometric { key, transform } => {
                let entry = self.table.get(*key)?;
                Cached {
                    bounds: entry.bounds,
                    best: (entry.best != u8::MAX)
                        .then(|| self.geometry.unmap_corner_move(entry.best, *transform)),
                }
            }
            CacheDescriptor::Topology { key, boxes } => {
                let entry = self.topology.get(*key)?;
                let best = if entry.best == u16::MAX {
                    None
                } else {
                    Some(topology::decode_move(
                        &self.geometry,
                        drawn,
                        entry.best,
                        boxes,
                    )?)
                };
                Cached {
                    bounds: entry.bounds,
                    best,
                }
            }
        };
        if entry.best.is_some_and(|edge| drawn & (1 << edge) != 0) {
            return None;
        }
        Some(entry)
    }
    fn store(&mut self, descriptor: &CacheDescriptor, entry: Cached) -> Result<(), Abort> {
        let merged = match descriptor {
            CacheDescriptor::Geometric { key, transform } => self.table.put(
                Entry {
                    key: *key,
                    bounds: entry.bounds,
                    best: entry
                        .best
                        .map(|e| self.geometry.map_corner_move(e, *transform))
                        .unwrap_or(u8::MAX),
                },
                self.dual_bounds,
            ),
            CacheDescriptor::Topology { key, boxes } => self.topology.put(
                TopologyEntry {
                    key: *key,
                    bounds: entry.bounds,
                    best: entry
                        .best
                        .map(|e| topology::encode_move(&self.geometry, e, boxes))
                        .unwrap_or(u16::MAX),
                },
                self.dual_bounds,
            ),
        }
        .map_err(Abort::Data)?;
        self.bound_merges += u64::from(merged);
        Ok(())
    }

    fn prepare_root_order(
        &mut self,
        drawn: u64,
        threats: u32,
        junctions: u32,
    ) -> Result<(), Abort> {
        self.root_prepared = true;
        if threats != 0 || junctions == 0 {
            return Ok(());
        }
        let mut available = self.geometry.all & !drawn;
        if self.corner_symmetry {
            available &= !self.geometry.duplicate_corner_moves(drawn);
        }
        while available != 0 {
            let edge = available.trailing_zeros() as usize;
            available &= available - 1;
            let visit = self.checkpoint().and_then(|()| {
                if self
                    .limits
                    .time
                    .is_some_and(|time| self.started.elapsed() >= time)
                {
                    Err(StopReason::TimeLimit)
                } else {
                    Ok(())
                }
            });
            if let Err(stop) = visit {
                self.root_preferences.fill(0);
                return Err(Abort::Limit(stop));
            }
            self.root_order_evaluations += 1;
            // A quiet root has no capturing move: its child is the opponent's
            // turn. Keep this estimate out of Node scores and cache bounds.
            let child = drawn | (1 << edge);
            self.root_preferences[edge] = match self.root_ordering {
                RootOrdering::Natural => 0,
                RootOrdering::Rounded => -evaluation::linear::estimate(&self.geometry, child) * 256,
                RootOrdering::Fine => -evaluation::linear::ordering_priority(&self.geometry, child),
            };
        }
        Ok(())
    }

    fn order(
        &self,
        drawn: u64,
        threats: u32,
        junctions: u32,
        preferred: Option<u8>,
        output: &mut [Candidate; 60],
    ) -> usize {
        let mut available = self.geometry.all & !drawn;
        let root_order = self.root_ordering != RootOrdering::Natural && drawn == self.root_drawn;
        let preferred = if self.corner_symmetry {
            available &= !self.geometry.duplicate_corner_moves(drawn);
            preferred.map(|edge| self.geometry.preferred_corner_move(drawn, edge))
        } else {
            preferred
        };
        let mut count = 0;
        while available != 0 {
            let edge = available.trailing_zeros() as u8;
            available &= available - 1;
            let captures = self.geometry.captures(drawn, edge);
            let mut next_threats = threats;
            let mut next_junctions = junctions;
            let mut rank = i32::from(captures) * 10_000;
            let mut adjacent = self.geometry.adjacent[edge as usize];
            while adjacent != 0 {
                let b = adjacent.trailing_zeros() as usize;
                adjacent &= adjacent - 1;
                let missing = (self.geometry.boxes[b] & !drawn).count_ones();
                next_threats = if missing == 2 {
                    next_threats | (1 << b)
                } else {
                    next_threats & !(1 << b)
                };
                match missing {
                    2 => rank -= 1_000,
                    3 => {
                        if !self.center_ordering {
                            rank -= 10;
                        }
                        next_junctions &= !(1 << b);
                    }
                    _ => {}
                }
            }
            if self.center_ordering {
                rank -= i32::from(self.geometry.radius[usize::from(edge)]);
            }
            if preferred == Some(edge) {
                rank += 100_000;
            }
            if root_order {
                // Priorities lie in [-6400,6400]. This scale preserves every
                // original tier and still fits i32 even at rank 120000.
                rank = rank * 16384 + i32::from(self.root_preferences[usize::from(edge)]);
            }
            output[count] = Candidate {
                edge,
                captures,
                threats: next_threats,
                junctions: next_junctions,
                rank,
            };
            count += 1;
        }
        output[..count].sort_unstable_by_key(|c| (-c.rank, c.edge));
        count
    }

    fn variation(&self, mut drawn: u64, mut next: Option<u8>, depth: u8) -> Vec<Move> {
        let mut result = Vec::new();
        for _ in 0..depth {
            let Some(edge) = next else {
                break;
            };
            if drawn & (1 << edge) != 0 {
                break;
            }
            result.push(self.geometry.moves[edge as usize]);
            drawn |= 1 << edge;
            let (descriptor, _, _) = self.cache_descriptor(drawn);
            next = self
                .cached(drawn, &descriptor)
                .filter(|entry| entry.bounds.kind() == Bound::Exact)
                .and_then(|entry| entry.best);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state(s: &Searcher, drawn: u64) -> State {
        State {
            drawn,
            threats: s.geometry.threats(drawn),
            junctions: s.geometry.junctions(drawn),
            coins: s.geometry.boxes[..usize::from(s.geometry.size.box_count())]
                .iter()
                .filter(|&&edges| edges & !drawn != 0)
                .count() as u8,
        }
    }

    #[test]
    fn material_does_not_promote_an_upper_only_maximum_after_an_unproved_alpha() {
        let mut s = Searcher::new(BoardSize::new(2).unwrap(), 8192)
            .unwrap()
            .with_capture_oracle(false)
            .with_capture_prefixes(false)
            .with_component_oracle(false);
        s.limits = SearchLimits {
            time: None,
            nodes: None,
            depth: 60,
            cancel: None,
        };
        let state = test_state(&s, 0);
        let depth = Depth {
            main: 12,
            tactical: 0,
        };
        let descriptor = s.cache_descriptor(0).0;
        // The actual empty-2x2 value is +2. A guessed +4 lower endpoint may
        // raise alpha, but its provenance must prevent a manufactured proof.
        s.store(
            &descriptor,
            Cached {
                bounds: Bounds::new(4, depth.key(), Bound::Lower, false),
                best: Some(0),
            },
        )
        .unwrap();
        let r = s.node(state, depth, -26, 26).unwrap();
        assert_eq!(
            r.score, 4,
            "exercise a full child report at the physical maximum"
        );
        assert!(
            !r.full,
            "a fail-low upper report is not a winning-move witness"
        );
        assert!(!s.cached(0, &descriptor).unwrap().bounds.full());
    }

    #[test]
    fn material_proved_maximum_lower_bounds_keep_their_witness_in_both_cache_layouts() {
        let size = BoardSize::FIVE;
        let remaining = [(1, 2), (1, 4), (3, 2), (3, 4), (2, 1), (2, 3), (2, 5)]
            .into_iter()
            .fold(0, |bits, (r, c)| {
                bits | (1 << Move::new(r, c).unwrap().index(size).unwrap())
            });
        let drawn = size.edge_mask() ^ remaining;
        let winning = Move::new(2, 3).unwrap().index(size).unwrap();
        for topology in [0, 60] {
            let mut s = Searcher::new(size, 8192)
                .unwrap()
                .with_topology_limit(topology)
                .unwrap();
            s.limits = SearchLimits {
                time: None,
                nodes: None,
                depth: 60,
                cancel: None,
            };
            let state = test_state(&s, drawn);
            assert_eq!(state.coins, 6);
            let descriptor = s.cache_descriptor(drawn).0;
            s.store(
                &descriptor,
                Cached {
                    bounds: Bounds::new(6, 0, Bound::Lower, true),
                    best: Some(winning),
                },
            )
            .unwrap();
            let r = s
                .node(
                    state,
                    Depth {
                        main: 2,
                        tactical: 0,
                    },
                    -26,
                    26,
                )
                .unwrap();
            assert!(r.full && r.score == 6 && r.best == Some(winning));
            assert_eq!(
                (s.nodes, s.material_cutoffs, s.material_cache_hits),
                (1, 1, 1)
            );
            let row = s.cached(drawn, &descriptor).unwrap();
            assert!(
                row.bounds.full() && row.bounds.kind() == Bound::Exact && row.best == Some(winning)
            );
        }
    }

    #[test]
    fn dual_rows_keep_cache_capacity_and_preserve_the_lower_witness() {
        assert_eq!(size_of::<Bounds>(), 6);
        assert_eq!(size_of::<Entry>(), 16);
        assert_eq!(size_of::<TopologyEntry>(), 56);
        let mut table = Table::new(16).unwrap();
        assert!(
            !table
                .put(
                    Entry {
                        key: 7,
                        bounds: Bounds::new(3, 64, Bound::Lower, true),
                        best: 9
                    },
                    true
                )
                .unwrap()
        );
        assert!(
            table
                .put(
                    Entry {
                        key: 7,
                        bounds: Bounds::new(3, 128, Bound::Upper, true),
                        best: 1
                    },
                    true
                )
                .unwrap()
        );
        let row = table.get(7).unwrap();
        assert_eq!(row.best, 9);
        assert_eq!(row.bounds.kind(), Bound::Exact);
        assert!(row.bounds.full() && row.bounds.dual());
        assert!(
            table
                .put(
                    Entry {
                        key: 7,
                        bounds: Bounds::new(4, 128, Bound::Lower, true),
                        best: 2
                    },
                    true
                )
                .is_err()
        );
        assert_eq!(table.get(7).unwrap().best, 9);
        assert_eq!(table.get(7).unwrap().bounds.score(), 3);
        assert!(
            !table
                .put(
                    Entry {
                        key: 8,
                        bounds: Bounds::new(-2, 0, Bound::Upper, true),
                        best: 3
                    },
                    true
                )
                .unwrap()
        );
        assert!(table.get(7).is_none());
        assert_eq!(table.get(8).unwrap().bounds.score(), -2);

        let key = GraphKey([7, 0, 0, 0, 0, 0]);
        let mut topology = TopologyTable::new(56).unwrap();
        topology
            .put(
                TopologyEntry {
                    key,
                    bounds: Bounds::new(3, 64, Bound::Upper, true),
                    best: 1,
                },
                true,
            )
            .unwrap();
        assert!(
            topology
                .put(
                    TopologyEntry {
                        key,
                        bounds: Bounds::new(3, 64, Bound::Lower, true),
                        best: 19
                    },
                    true
                )
                .unwrap()
        );
        let row = topology.get(key).unwrap();
        assert_eq!(row.best, 19);
        assert!(row.bounds.full() && row.bounds.dual());
        assert_eq!(row.bounds.kind(), Bound::Exact);
        assert!(
            topology
                .put(
                    TopologyEntry {
                        key,
                        bounds: Bounds::new(2, 0, Bound::Upper, true),
                        best: 0
                    },
                    true
                )
                .is_err()
        );
        assert_eq!(topology.get(key).unwrap().best, 19);
    }

    #[test]
    fn single_mode_and_heuristic_replacement_never_join_bounds() {
        for dual in [false, true] {
            let mut table = Table::new(16).unwrap();
            table
                .put(
                    Entry {
                        key: 0,
                        bounds: Bounds::new(3, 64, Bound::Lower, true),
                        best: 7,
                    },
                    dual,
                )
                .unwrap();
            table
                .put(
                    Entry {
                        key: 0,
                        bounds: Bounds::new(3, 128, Bound::Upper, false),
                        best: 1,
                    },
                    dual,
                )
                .unwrap();
            let row = table.get(0).unwrap();
            assert_eq!(row.bounds.kind(), Bound::Upper);
            assert!(!row.bounds.full() && !row.bounds.dual());
            assert_eq!(row.best, 1);
        }
        let mut table = Table::new(16).unwrap();
        table
            .put(
                Entry {
                    key: 0,
                    bounds: Bounds::new(3, 64, Bound::Lower, true),
                    best: 7,
                },
                false,
            )
            .unwrap();
        table
            .put(
                Entry {
                    key: 0,
                    bounds: Bounds::new(3, 64, Bound::Upper, true),
                    best: 1,
                },
                false,
            )
            .unwrap();
        assert_eq!(table.get(0).unwrap().bounds.kind(), Bound::Upper);
        assert!(!table.get(0).unwrap().bounds.dual());
    }

    #[test]
    fn locally_updated_threats_and_junctions_match_every_child_board() {
        for side in [2, 5] {
            let size = BoardSize::new(side).unwrap();
            let search = Searcher::new(size, 0).unwrap();
            let mut random = 818u64;
            let samples = if side == 2 {
                size.edge_mask() + 1
            } else {
                2000
            };
            for ordinal in 0..samples {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let drawn = if side == 2 {
                    ordinal
                } else {
                    random & size.edge_mask()
                };
                let threats = search.geometry.threats(drawn);
                let junctions = search.geometry.junctions(drawn);
                let mut moves = [Candidate::EMPTY; 60];
                let count = search.order(drawn, threats, junctions, None, &mut moves);
                for candidate in &moves[..count] {
                    let child = drawn | (1 << candidate.edge);
                    assert_eq!(candidate.threats, search.geometry.threats(child));
                    assert_eq!(candidate.junctions, search.geometry.junctions(child));
                }
            }
        }
    }
}
