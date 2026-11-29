//! Experimental bounded UCT search, not the default playing engine.
//! Samples are estimates; proofs require all distinct
//! children or a proved move attaining the physical upper bound. Values are
//! backed up in the mover's perspective, retaining captures and extra turns.
use crate::{
    Analysis, BoardSize, Error, Position, SearchLimits, StopReason, chains, endgame,
    evaluation::{self, Evaluation},
    geometry::Geometry,
    search::{RootOrdering, checkpoint},
};
use std::{
    mem::size_of,
    time::{Duration, Instant},
};

const NONE: u32 = u32::MAX;
const UNKNOWN: i8 = 127;
#[derive(Clone, Copy)]
struct Node {
    drawn: u64,
    key: u64,
    unexpanded: u64,
    visits: u64,
    total: f64,
    first: u32,
    next: u32,
    proof: i8,
    best: u8,
    edge: u8,
    captures: u8,
    coins: u8,
    checked: bool,
    children: u8,
    prior: i8,
}
impl Node {
    fn new(g: &Geometry, drawn: u64, edge: u8, captures: u8) -> Self {
        Self {
            drawn,
            key: g.canonical(drawn).0,
            unexpanded: g.all & !drawn,
            visits: 0,
            total: 0.0,
            first: NONE,
            next: NONE,
            proof: UNKNOWN,
            best: u8::MAX,
            edge,
            captures,
            coins: g.boxes[..usize::from(g.size.box_count())]
                .iter()
                .filter(|&&edges| edges & !drawn != 0)
                .count() as u8,
            checked: false,
            children: 0,
            prior: 0,
        }
    }
    fn value(self) -> f64 {
        if self.proof != UNKNOWN {
            f64::from(self.proof)
        } else if self.visits == 0 {
            0.0
        } else {
            self.total / self.visits as f64
        }
    }
}
// Boolean: raw tablebase (true) or portable graph table (false).
pub(crate) type PersistentProbe = Option<(i16, Option<u8>, bool)>;

pub struct MonteCarlo {
    geometry: Geometry,
    tree: Vec<Node>,
    capacity: usize,
    simulations: u64,
}
impl MonteCarlo {
    pub fn new(size: BoardSize, tree_bytes: usize) -> Result<Self, Error> {
        let capacity = (tree_bytes / size_of::<Node>()).min(u32::MAX as usize);
        let mut tree = Vec::new();
        tree.try_reserve_exact(capacity)
            .map_err(|e| Error(format!("cannot allocate Monte Carlo tree: {e}")))?;
        Ok(Self {
            geometry: Geometry::new(size),
            tree,
            capacity,
            simulations: 10_000,
        })
    }
    pub fn with_simulations(mut self, count: u64) -> Self {
        self.simulations = count;
        self
    }
    pub fn tree_bytes(&self) -> usize {
        self.tree.capacity() * size_of::<Node>()
    }
    pub fn analyze(&mut self, position: Position, limits: SearchLimits) -> Result<Analysis, Error> {
        self.analyze_with_oracle(position, limits, |_| Ok(None))
    }
    pub(crate) fn analyze_with_oracle(
        &mut self,
        p: Position,
        limits: SearchLimits,
        mut persistent: impl FnMut(u64) -> Result<PersistentProbe, Error>,
    ) -> Result<Analysis, Error> {
        if p.size() != self.geometry.size {
            return Err(Error(
                "Monte Carlo board size does not match position".into(),
            ));
        }
        self.tree.clear();
        let started = Instant::now();
        let mut result = Analysis {
            best_move: fallback(&self.geometry, p.drawn())
                .map(|e| self.geometry.moves[usize::from(e)]),
            value: 0,
            exact: p.is_over(),
            completed_depth: 0,
            stopped: if p.is_over() {
                StopReason::Solved
            } else {
                StopReason::SimulationLimit
            },
            nodes: 0,
            table_hits: 0,
            endgame_hits: 0,
            tablebase_hits: 0,
            topology_nodes: 0,
            topology_hits: 0,
            topology_branches: 0,
            topology_truncated: 0,
            reduced_hits: 0,
            evaluation: Evaluation::Playout,
            heuristic_leaves: 0,
            quiescence_limit: 0,
            quiescence_nodes: 0,
            center_ordering: false,
            root_ordering: RootOrdering::Natural,
            root_order_evaluations: 0,
            material_bounds: false,
            material_cutoffs: 0,
            material_cache_hits: 0,
            corner_symmetry: false,
            corner_pruned: 0,
            dual_bounds: false,
            bound_merges: 0,
            dual_hits: 0,
            principal_variation_search: false,
            scout_searches: 0,
            scout_researches: 0,
            chain_hits: 0,
            component_nodes: 0,
            component_hits: 0,
            prefix_hits: 0,
            prefix_boxes: 0,
            playout_nodes: 0,
            simulations: 0,
            search_method: "monte-carlo",
            elapsed: Duration::ZERO,
            table_bytes: self.tree_bytes(),
            principal_variation: Vec::new(),
        };
        if p.is_over() || self.simulations == 0 {
            return Ok(result);
        }
        if let Err(stop) = checkpoint(&mut result.nodes, &limits, started) {
            result.stopped = stop;
            result.elapsed = started.elapsed();
            return Ok(result);
        }
        let mut root = Node::new(&self.geometry, p.drawn(), u8::MAX, 0);
        match probe(
            &self.geometry,
            root.drawn,
            &mut persistent,
            &mut result,
            &limits,
            started,
        ) {
            Ok(Some((value, best))) => {
                result.value = value;
                result.best_move = best.map(|e| self.geometry.moves[usize::from(e)]);
                result.exact = true;
                result.stopped = StopReason::Solved;
                result.elapsed = started.elapsed();
                result.principal_variation.extend(result.best_move);
                return Ok(result);
            }
            Ok(None) => root.checked = true,
            Err(Failure::Limit(stop)) => {
                result.stopped = stop;
                result.elapsed = started.elapsed();
                return Ok(result);
            }
            Err(Failure::Data(error)) => return Err(error),
        }
        if limits.depth == 0 {
            result.heuristic_leaves += 1;
            let sample = evaluation::sample(&self.geometry, root.drawn, root.key ^ 0x818, || {
                checkpoint(&mut result.nodes, &limits, started)?;
                result.playout_nodes += 1;
                Ok(())
            });
            match sample {
                Ok(value) => {
                    result.value = value;
                    result.stopped = StopReason::DepthLimit;
                    result.simulations = 1;
                }
                Err(stop) => result.stopped = stop,
            }
            result.elapsed = started.elapsed();
            return Ok(result);
        }
        if self.capacity == 0 {
            result.stopped = StopReason::MemoryLimit;
            result.elapsed = started.elapsed();
            return Ok(result);
        }
        self.tree.push(root);
        let mut random = root.key ^ 0x818534841524b;
        for _ in 0..self.simulations {
            let mut path = [0u32; 61];
            let mut length = 1usize;
            let mut current = 0u32;
            let iteration = (|| -> Result<i16, Failure> {
                loop {
                    checkpoint(&mut result.nodes, &limits, started).map_err(Failure::Limit)?;
                    let node = self.tree[current as usize];
                    if node.proof != UNKNOWN {
                        return Ok(i16::from(node.proof));
                    }
                    if !node.checked {
                        match probe(
                            &self.geometry,
                            node.drawn,
                            &mut persistent,
                            &mut result,
                            &limits,
                            started,
                        )? {
                            Some((value, best)) => {
                                let leaf = &mut self.tree[current as usize];
                                leaf.proof = value as i8;
                                leaf.best = best.unwrap_or(u8::MAX);
                                leaf.checked = true;
                                return Ok(value);
                            }
                            None => self.tree[current as usize].checked = true,
                        }
                        result.heuristic_leaves += 1;
                        return evaluation::sample(
                            &self.geometry,
                            node.drawn,
                            next_random(&mut random),
                            || {
                                checkpoint(&mut result.nodes, &limits, started)?;
                                result.playout_nodes += 1;
                                Ok(())
                            },
                        )
                        .map_err(Failure::Limit);
                    }
                    if length > usize::from(limits.depth) {
                        result.heuristic_leaves += 1;
                        return evaluation::sample(
                            &self.geometry,
                            node.drawn,
                            next_random(&mut random),
                            || {
                                checkpoint(&mut result.nodes, &limits, started)?;
                                result.playout_nodes += 1;
                                Ok(())
                            },
                        )
                        .map_err(Failure::Limit);
                    }
                    // Widen gradually: expanding every legal reply before
                    // revisiting any reply makes shallow estimates average
                    // over many blunders instead of learning best responses.
                    let width = (node.visits as f64).sqrt().max(1.0) as u8;
                    let child =
                        if node.unexpanded != 0 && (node.first == NONE || node.children < width) {
                            let edge =
                                expansion(&self.geometry, node.drawn, node.unexpanded, &mut random);
                            self.tree[current as usize].unexpanded &= !(1 << edge);
                            let drawn = node.drawn | (1 << edge);
                            let key = self.geometry.canonical(drawn).0;
                            let mut existing = node.first;
                            while existing != NONE && self.tree[existing as usize].key != key {
                                existing = self.tree[existing as usize].next;
                            }
                            if existing != NONE {
                                existing
                            } else {
                                if self.tree.len() >= self.capacity {
                                    return Err(Failure::Limit(StopReason::MemoryLimit));
                                }
                                let mut child = Node::new(
                                    &self.geometry,
                                    drawn,
                                    edge,
                                    self.geometry.captures(node.drawn, edge),
                                );
                                child.prior =
                                    move_prior(&self.geometry, node.drawn, edge, child.captures);
                                child.next = node.first;
                                let index = self.tree.len() as u32;
                                self.tree.push(child);
                                self.tree[current as usize].first = index;
                                self.tree[current as usize].children += 1;
                                index
                            }
                        } else {
                            select(&self.tree, current)
                        };
                    if child == NONE {
                        return Err(Failure::Data(Error(
                            "Monte Carlo node has no continuation".into(),
                        )));
                    }
                    path[length] = child;
                    length += 1;
                    current = child;
                }
            })();
            let mut value = match iteration {
                Ok(value) => value,
                Err(Failure::Limit(stop)) => {
                    result.stopped = stop;
                    break;
                }
                Err(Failure::Data(error)) => return Err(error),
            };
            result.simulations += 1;
            result.completed_depth = result.completed_depth.max((length - 1) as u8);
            for &id in path[..length].iter().rev() {
                let node = &mut self.tree[id as usize];
                node.visits += 1;
                node.total += f64::from(value);
                value = if node.captures > 0 {
                    i16::from(node.captures) + value
                } else {
                    -value
                };
                prove(&mut self.tree, id);
            }
            if self.tree[0].proof != UNKNOWN {
                result.exact = true;
                result.stopped = StopReason::Solved;
                break;
            }
        }
        if let Some(edge) = recommend(&self.tree, 0) {
            result.best_move = Some(self.geometry.moves[usize::from(edge)]);
            if result.exact {
                result.value = i16::from(self.tree[0].proof);
            } else if let Some(child) = child_for(&self.tree, 0, edge) {
                result.value = parent_value(self.tree[child as usize]).round() as i16;
            }
            let mut current = 0u32;
            for _ in 0..60 {
                let Some(edge) = recommend(&self.tree, current) else {
                    break;
                };
                result
                    .principal_variation
                    .push(self.geometry.moves[usize::from(edge)]);
                let Some(child) = child_for(&self.tree, current, edge) else {
                    break;
                };
                current = child;
            }
        }
        result.elapsed = started.elapsed();
        Ok(result)
    }
}

enum Failure {
    Limit(StopReason),
    Data(Error),
}
fn probe(
    g: &Geometry,
    drawn: u64,
    persistent: &mut impl FnMut(u64) -> Result<PersistentProbe, Error>,
    result: &mut Analysis,
    limits: &SearchLimits,
    started: Instant,
) -> Result<Option<(i16, Option<u8>)>, Failure> {
    if drawn == g.all {
        return Ok(Some((0, None)));
    }
    if let Some((value, best, raw)) = persistent(drawn).map_err(Failure::Data)? {
        if best.is_none_or(|e| e >= g.size.edge_count() || drawn & (1 << e) != 0) {
            return Err(Failure::Data(Error(
                "exact Monte Carlo oracle returned no legal action".into(),
            )));
        }
        if raw {
            result.tablebase_hits += 1;
        } else {
            result.reduced_hits += 1;
        }
        return Ok(Some((value, best)));
    }
    let threats = g.threats(drawn);
    if threats == 0 {
        if let Some(ending) = endgame::solve(g, drawn) {
            result.endgame_hits += 1;
            return Ok(Some((
                ending.value,
                Some(ending.best_move.index(g.size).expect("endgame move")),
            )));
        }
    } else if let Some(chain) = chains::find(g, drawn) {
        checkpoint(&mut result.nodes, limits, started).map_err(Failure::Limit)?;
        if let Some((rest, _)) = probe(g, drawn | chain.edges, persistent, result, limits, started)?
        {
            result.chain_hits += 1;
            let take = i16::from(chain.boxes) + rest;
            let keep = chain
                .handout
                .map(|k| i16::from(chain.boxes) - 2 * i16::from(k) - rest);
            return Ok(Some(if keep.is_some_and(|score| score > take) {
                (keep.unwrap(), Some(chain.offer.unwrap_or(chain.capture)))
            } else {
                (take, Some(chain.capture))
            }));
        }
    }
    Ok(None)
}
fn parent_value(child: Node) -> f64 {
    if child.captures > 0 {
        f64::from(child.captures) + child.value()
    } else {
        -child.value()
    }
}
fn select(tree: &[Node], parent: u32) -> u32 {
    let node = tree[parent as usize];
    let log = (node.visits.max(1) as f64).ln();
    let mut current = node.first;
    let mut best = NONE;
    let mut highest = f64::NEG_INFINITY;
    while current != NONE {
        let child = tree[current as usize];
        let score = if child.visits == 0 {
            f64::INFINITY
        } else {
            parent_value(child) / 4.0
                + (2.0 * log / child.visits as f64).sqrt()
                + f64::from(child.prior) / (4.0 * ((child.visits + 1) as f64).sqrt())
        };
        if score > highest {
            highest = score;
            best = current;
        }
        current = child.next;
    }
    best
}
fn prove(tree: &mut [Node], parent: u32) {
    let node = tree[parent as usize];
    if node.proof != UNKNOWN {
        return;
    }
    let mut current = node.first;
    let mut complete = node.unexpanded == 0;
    let mut best = i16::MIN;
    let mut edge = u8::MAX;
    while current != NONE {
        let child = tree[current as usize];
        if child.proof == UNKNOWN {
            complete = false;
        } else {
            let value = parent_value(child) as i16;
            if value > best {
                best = value;
                edge = child.edge;
            }
        }
        current = child.next;
    }
    if edge != u8::MAX && (complete || best == i16::from(node.coins)) {
        tree[parent as usize].proof = best as i8;
        tree[parent as usize].best = edge;
    }
}
fn recommend(tree: &[Node], parent: u32) -> Option<u8> {
    let node = tree[parent as usize];
    if node.proof != UNKNOWN {
        return (node.best != u8::MAX).then_some(node.best);
    }
    let mut current = node.first;
    let mut best = None;
    let mut visits = 0;
    let mut value = f64::NEG_INFINITY;
    while current != NONE {
        let child = tree[current as usize];
        let q = parent_value(child);
        if child.visits > visits || (child.visits == visits && child.visits > 0 && q > value) {
            best = Some(child.edge);
            visits = child.visits;
            value = q;
        }
        current = child.next;
    }
    best
}
fn child_for(tree: &[Node], parent: u32, edge: u8) -> Option<u32> {
    let mut id = tree[parent as usize].first;
    while id != NONE {
        if tree[id as usize].edge == edge {
            return Some(id);
        }
        id = tree[id as usize].next;
    }
    None
}
fn next_random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
fn expansion(g: &Geometry, drawn: u64, available: u64, random: &mut u64) -> u8 {
    let mut bits = available;
    let mut best = 0;
    let mut rank = i32::MIN;
    let mut ties = 0;
    while bits != 0 {
        let e = bits.trailing_zeros() as u8;
        bits &= bits - 1;
        let captures = g.captures(drawn, e);
        let mut adjacent = g.adjacent[usize::from(e)];
        let mut safe = true;
        while adjacent != 0 {
            let b = adjacent.trailing_zeros() as usize;
            adjacent &= adjacent - 1;
            safe &= (g.boxes[b] & !drawn).count_ones() >= 3;
        }
        let score = if captures > 0 {
            100 + i32::from(captures)
        } else if safe {
            10
        } else {
            0
        };
        if score > rank {
            rank = score;
            best = e;
            ties = 1;
        } else if score == rank {
            ties += 1;
            if next_random(random) % ties == 0 {
                best = e;
            }
        }
    }
    best
}
fn fallback(g: &Geometry, drawn: u64) -> Option<u8> {
    let available = g.all & !drawn;
    if available == 0 {
        None
    } else {
        Some(expansion(g, drawn, available, &mut 818))
    }
}

// A temporary tactical prior, never a legal-move pruning rule. The bias fades
// with visits so deliberate sacrifices and handouts remain searchable.
fn move_prior(g: &Geometry, drawn: u64, edge: u8, captures: u8) -> i8 {
    if captures > 0 {
        return 1;
    }
    if g.threats(drawn) != 0 {
        return -4;
    }
    let mut adjacent = g.adjacent[usize::from(edge)];
    while adjacent != 0 {
        let b = adjacent.trailing_zeros() as usize;
        adjacent &= adjacent - 1;
        if (g.boxes[b] & !drawn).count_ones() == 2 {
            return -4;
        }
    }
    0
}
