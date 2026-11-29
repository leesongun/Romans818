//! Capture prefixes preserve the last two/four-box control decision. Every
//! removed move captures boxes and retains the mover, so V(input)=gain+V(core).
use super::{Graph, GraphMove, MAX};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Normalization {
    #[default]
    None,
    CapturePrefixes,
}
impl Normalization {
    pub fn backend(self) -> &'static str {
        match self {
            Self::None => "graph-v1",
            Self::CapturePrefixes => "graph-prefix-v1",
        }
    }
    pub fn apply(self, graph: Graph, branch_limit: u64) -> Normalized {
        let canonical = graph.canonicalize(branch_limit);
        let plain = Normalized {
            key: canonical.key,
            captures: 0,
            first: None,
            coins: canonical.coins,
            complete: canonical.complete,
            branches: canonical.branches,
            order: canonical.order,
        };
        if self == Self::None {
            return plain;
        }
        let prefix = normalize(canonical.key.graph().expect("encoded canonical graph"));
        if prefix.captures == 0 {
            return plain;
        }
        let core = prefix
            .graph
            .canonicalize(branch_limit.saturating_sub(canonical.branches));
        let mut order = [u8::MAX; MAX];
        for (v, slot) in order[..usize::from(core.coins)].iter_mut().enumerate() {
            *slot = canonical.order[usize::from(prefix.order[usize::from(core.order[v])])];
        }
        Normalized {
            key: core.key,
            captures: prefix.captures,
            first: prefix.first.map(|action| mapped(action, &canonical.order)),
            coins: core.coins,
            complete: canonical.complete && core.complete,
            branches: canonical.branches + core.branches,
            order,
        }
    }
    /// Normalize a physical board while retaining an exact physical embedding
    /// of the residual graph. The returned mask includes every prefix capture.
    pub fn apply_drawn(
        self,
        size: crate::BoardSize,
        drawn: u64,
        branch_limit: u64,
    ) -> Result<(Normalized, u64), crate::Error> {
        if drawn & !size.edge_mask() != 0 {
            return Err(crate::Error::new(
                "position contains edges outside the board",
            ));
        }
        let embedding = super::Embedding::from_board(size, drawn);
        let core = self.apply(embedding.graph, branch_limit);
        let retained = core.order[..usize::from(core.coins)]
            .iter()
            .fold(0u32, |mask, &v| mask | (1 << v));
        let mut result = drawn;
        for v in 0..embedding.graph.coins() {
            if retained & (1 << v) == 0 {
                let b = embedding.boxes[usize::from(v)];
                result |= crate::board::box_mask(size, b / size.side(), b % size.side());
            }
        }
        Ok((core, result))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Normalized {
    pub key: super::GraphKey,
    pub captures: u8,
    pub first: Option<GraphMove>,
    pub coins: u8,
    pub complete: bool,
    pub branches: u64,
    order: [u8; MAX],
}
impl Normalized {
    pub(crate) fn representative(graph: Graph) -> Self {
        let canonical = graph.representative();
        Self {
            key: canonical.key,
            captures: 0,
            first: None,
            coins: canonical.coins,
            complete: canonical.complete,
            branches: 0,
            order: canonical.order,
        }
    }
    /// Map an action on the canonical residual graph back to the input graph.
    pub fn map_action(self, action: GraphMove) -> Option<GraphMove> {
        if action.coin >= self.coins
            || action
                .other
                .is_some_and(|other| other >= self.coins || other == action.coin)
        {
            return None;
        }
        Some(mapped(action, &self.order))
    }
}

#[derive(Clone, Debug)]
pub struct Prefix {
    pub graph: Graph,
    pub captures: u8,
    /// An optimal first action, indexed in the original input graph.
    pub first: Option<GraphMove>,
    pub(crate) order: [u8; MAX],
}
impl Prefix {
    pub fn removed_coins(&self) -> u32 {
        let original = self.graph.coins() + self.captures;
        let retained = self.order[..usize::from(self.graph.coins())]
            .iter()
            .fold(0u32, |bits, &v| bits | (1 << v));
        ((1u32 << original) - 1) & !retained
    }
}

/// Find one capture that is shared by an optimal policy. A half-open path
/// stops at ground or a junction and retains its last two coins. A path with
/// two capturable ends retains four. Paths too short to offer a handout can
/// be collected. No noncapturing handout decision is made here.
pub fn forced_move(graph: Graph) -> Option<GraphMove> {
    for start in 0..graph.n {
        if graph.degree(start) != Some(1) {
            continue;
        }
        let mut previous = None;
        let mut current = start;
        let mut length = 0;
        let closed = loop {
            length += 1;
            if previous.is_some() && graph.degree(current) == Some(1) {
                break true;
            }
            if graph.ground[usize::from(current)] != 0 {
                break false;
            }
            let links =
                graph.links[usize::from(current)] & !previous.map(|v| 1u32 << v).unwrap_or(0);
            debug_assert!(links != 0);
            let next = links.trailing_zeros() as u8;
            if graph.degree(next).expect("active neighbor") >= 3 {
                break false;
            }
            previous = Some(current);
            current = next;
        };
        let safe = if closed { length != 4 } else { length != 2 };
        if !safe {
            continue;
        }
        let other = (graph.links[usize::from(start)] != 0)
            .then(|| graph.links[usize::from(start)].trailing_zeros() as u8);
        return Some(ordered(start, other));
    }
    None
}

/// Repeated optimal capture prefixes, with an exact score offset. Vertex
/// labels influence which equally valid prefix is chosen; canonical storage
/// normalizes a canonical input to make that choice reproducible.
pub fn normalize(mut graph: Graph) -> Prefix {
    let mut order = [u8::MAX; MAX];
    for (v, slot) in order[..usize::from(graph.n)].iter_mut().enumerate() {
        *slot = v as u8;
    }
    let mut first = None;
    let mut captures = 0;
    while let Some(action) = forced_move(graph) {
        first.get_or_insert_with(|| mapped(action, &order));
        let removed = (1u32 << action.coin) | action.other.map(|v| 1u32 << v).unwrap_or(0);
        let mut next_order = [u8::MAX; MAX];
        let mut cursor = 0;
        for v in 0..graph.n {
            if removed & (1 << v) != 0 && graph.degree(v) == Some(1) {
                continue;
            }
            next_order[cursor] = order[usize::from(v)];
            cursor += 1;
        }
        let (next, taken) = graph.play(action).expect("generated prefix capture");
        assert!(taken > 0, "capture normalization must retain the turn");
        debug_assert_eq!(cursor, usize::from(next.n));
        captures += taken;
        graph = next;
        order = next_order;
    }
    Prefix {
        graph,
        captures,
        first,
        order,
    }
}
fn ordered(coin: u8, other: Option<u8>) -> GraphMove {
    match other {
        Some(other) if coin > other => GraphMove {
            coin: other,
            other: Some(coin),
        },
        _ => GraphMove { coin, other },
    }
}
fn mapped(action: GraphMove, order: &[u8; MAX]) -> GraphMove {
    ordered(
        order[usize::from(action.coin)],
        action.other.map(|v| order[usize::from(v)]),
    )
}
