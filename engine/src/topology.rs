//! Exact strings-and-coins representation and graph-isomorphism reduction.
//!
//! Coins are unclaimed boxes. Links are undrawn interior edges; a count of
//! ground links represents undrawn boundary edges. Ground is never captured.
//! Relabeling coins, permuting disconnected components, and exchanging parallel
//! ground links preserve the complete game, including the option to decline a
//! capture. No greedy capture removal or heuristic equivalence is used here.
use crate::{
    BoardSize, Error, Move, Position,
    board::{adjacent_boxes, box_mask},
    geometry::Geometry,
};
pub mod capture;
pub mod census;
pub mod packed;

const MAX: usize = 25;
const GROUND: u8 = 25;

/// Complete, collision-checkable graph identity: 5 size bits, 75 ground-link
/// bits, and 300 upper-triangle adjacency bits. Four high bits are reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GraphKey(pub(crate) [u64; 6]);

impl GraphKey {
    pub fn compact_len(self) -> usize {
        let n = (self.0[0] & 31) as usize;
        1 + (3 * n + n * n.saturating_sub(1) / 2).div_ceil(8)
    }
    /// Variable-size exact representation: coin count, three ground-link bits
    /// per coin, then the active upper triangle. Unused/padding bits are zero.
    pub fn compact(self) -> Vec<u8> {
        let n = (self.0[0] & 31) as usize;
        let bits = 3 * n + n * n.saturating_sub(1) / 2;
        let mut bytes = vec![0; 1 + bits.div_ceil(8)];
        bytes[0] = n as u8;
        let mut cursor = 0;
        for v in 0..n {
            write_bits(&mut bytes[1..], cursor, 3, get_bits(&self.0, 5 + 3 * v, 3));
            cursor += 3;
        }
        let mut bit = 80;
        for v in 0..25 {
            for w in v + 1..25 {
                if w < n {
                    write_bits(&mut bytes[1..], cursor, 1, get_bits(&self.0, bit, 1));
                    cursor += 1;
                }
                bit += 1;
            }
        }
        bytes
    }
    pub fn from_compact(bytes: &[u8]) -> Result<Self, Error> {
        let n = usize::from(
            *bytes
                .first()
                .ok_or_else(|| Error("empty compact graph key".into()))?,
        );
        if n > 25 {
            return Err(Error("compact graph key exceeds 25 coins".into()));
        }
        let bits = 3 * n + n * n.saturating_sub(1) / 2;
        if bytes.len() != 1 + bits.div_ceil(8)
            || (bits % 8 != 0 && bytes.last().is_some_and(|last| last >> (bits % 8) != 0))
        {
            return Err(Error("invalid compact graph length or padding".into()));
        }
        let mut words = [0; 6];
        put_bits(&mut words, 0, 5, n as u64);
        let mut cursor = 0;
        for v in 0..n {
            put_bits(&mut words, 5 + 3 * v, 3, read_bits(&bytes[1..], cursor, 3));
            cursor += 3;
        }
        let mut bit = 80;
        for v in 0..25 {
            for w in v + 1..25 {
                if w < n {
                    put_bits(&mut words, bit, 1, read_bits(&bytes[1..], cursor, 1));
                    cursor += 1;
                }
                bit += 1;
            }
        }
        Self::from_words(words)
    }
    pub fn from_words(words: [u64; 6]) -> Result<Self, Error> {
        let key = Self(words);
        key.graph()?;
        Ok(key)
    }
    pub fn words(self) -> [u64; 6] {
        self.0
    }
    pub fn to_hex(self) -> String {
        self.0
            .iter()
            .rev()
            .map(|word| format!("{word:016x}"))
            .collect()
    }
    pub fn graph(self) -> Result<Graph, Error> {
        if self.0[5] >> 60 != 0 {
            return Err(Error("reserved topology key bits are nonzero".into()));
        }
        let n = (self.0[0] & 31) as u8;
        if n > 25 {
            return Err(Error("topology key exceeds 25 coins".into()));
        }
        let mut ground = [0; MAX];
        let mut links = [0u32; MAX];
        for (v, count) in ground.iter_mut().enumerate() {
            *count = get_bits(&self.0, 5 + 3 * v, 3) as u8;
        }
        let mut bit = 80;
        for (v, row) in links.iter_mut().enumerate() {
            for w in v + 1..MAX {
                if get_bits(&self.0, bit, 1) != 0 {
                    *row |= 1 << w;
                }
                bit += 1;
            }
        }
        for v in 0..MAX {
            let mut row = links[v];
            while row != 0 {
                let w = row.trailing_zeros() as usize;
                row &= row - 1;
                links[w] |= 1 << v;
            }
        }
        Graph::new(n, links, ground)
    }
}
fn write_bits(bytes: &mut [u8], offset: usize, count: usize, value: u64) {
    for i in 0..count {
        if value & (1 << i) != 0 {
            bytes[(offset + i) / 8] |= 1 << ((offset + i) % 8);
        }
    }
}
fn read_bits(bytes: &[u8], offset: usize, count: usize) -> u64 {
    (0..count).fold(0, |value, i| {
        value | (u64::from((bytes[(offset + i) / 8] >> ((offset + i) % 8)) & 1) << i)
    })
}

fn get_bits(words: &[u64; 6], offset: usize, count: usize) -> u64 {
    let word = offset / 64;
    let shift = offset % 64;
    let low = words[word] >> shift;
    let high = if shift + count > 64 {
        words[word + 1] << (64 - shift)
    } else {
        0
    };
    (low | high) & ((1 << count) - 1)
}
fn put_bits(words: &mut [u64; 6], offset: usize, count: usize, value: u64) {
    let word = offset / 64;
    let shift = offset % 64;
    words[word] |= value << shift;
    if shift + count > 64 {
        words[word + 1] |= value >> (64 - shift);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GraphMove {
    pub coin: u8,
    pub other: Option<u8>,
}
impl GraphMove {
    /// Coin/ground code used by portable tables and external stores.
    pub fn code(self) -> u16 {
        let b = self.other.unwrap_or(GROUND);
        let (a, b) = if self.coin <= b {
            (self.coin, b)
        } else {
            (b, self.coin)
        };
        u16::from(a) * 26 + u16::from(b)
    }
    /// Decode a canonical coin/ground action; reject codes outside the format.
    pub fn from_code(code: u16) -> Option<Self> {
        if code >= 25 * 26 {
            return None;
        }
        let a = (code / 26) as u8;
        let b = (code % 26) as u8;
        if a >= GROUND || b > GROUND || a >= b {
            None
        } else {
            Some(Self {
                coin: a,
                other: if b == GROUND { None } else { Some(b) },
            })
        }
    }
}

/// Active coins have degree 1..=4. Isolated (already captured) coins are absent.
/// Interior links are simple; each coin can also have up to four ground links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Graph {
    n: u8,
    links: [u32; MAX],
    ground: [u8; MAX],
}

impl Graph {
    pub fn new(n: u8, links: [u32; MAX], ground: [u8; MAX]) -> Result<Self, Error> {
        if n > 25 {
            return Err(Error("a topology graph has at most 25 coins".into()));
        }
        let mask = (1u32 << n) - 1;
        for v in 0..MAX {
            if v >= usize::from(n) {
                if links[v] != 0 || ground[v] != 0 {
                    return Err(Error("unused topology vertices must be zero".into()));
                }
                continue;
            }
            let degree = links[v].count_ones() + u32::from(ground[v]);
            if links[v] & !mask != 0 || links[v] & (1 << v) != 0 || !(1..=4).contains(&degree) {
                return Err(Error("invalid coin links or degree".into()));
            }
            for (w, row) in links[..usize::from(n)].iter().enumerate() {
                if (links[v] & (1 << w) != 0) != (*row & (1 << v) != 0) {
                    return Err(Error("topology links must be symmetric".into()));
                }
            }
        }
        Ok(Self { n, links, ground })
    }
    pub fn from_position(position: Position) -> Self {
        Embedding::from_position(position).graph
    }
    pub fn from_drawn(size: BoardSize, drawn: u64) -> Result<Self, Error> {
        if drawn & !size.edge_mask() != 0 {
            return Err(Error("topology input contains out-of-board edges".into()));
        }
        Ok(Embedding::from_board(size, drawn).graph)
    }
    pub fn coins(self) -> u8 {
        self.n
    }
    pub(crate) fn representative(self) -> Canonical {
        let mut order = [0; MAX];
        for (v, slot) in order[..usize::from(self.n)].iter_mut().enumerate() {
            *slot = v as u8;
        }
        Canonical {
            key: self.key(&order),
            order,
            coins: self.n,
            complete: self.n == 0,
            branches: 0,
        }
    }
    pub fn edge_count(self) -> u8 {
        (self.links[..usize::from(self.n)]
            .iter()
            .map(|r| r.count_ones())
            .sum::<u32>()
            / 2
            + self.ground[..usize::from(self.n)]
                .iter()
                .map(|v| u32::from(*v))
                .sum::<u32>()) as u8
    }
    pub fn degree(self, coin: u8) -> Option<u8> {
        (coin < self.n).then(|| {
            self.links[usize::from(coin)].count_ones() as u8 + self.ground[usize::from(coin)]
        })
    }
    pub fn moves(self) -> Vec<GraphMove> {
        let mut moves = Vec::with_capacity(usize::from(self.edge_count()));
        for coin in 0..self.n {
            if self.ground[usize::from(coin)] > 0 {
                moves.push(GraphMove { coin, other: None });
            }
            let mut links = self.links[usize::from(coin)] & !((1u32 << (coin + 1)) - 1);
            while links != 0 {
                let other = links.trailing_zeros() as u8;
                links &= links - 1;
                moves.push(GraphMove {
                    coin,
                    other: Some(other),
                });
            }
        }
        moves
    }
    pub fn play(self, mv: GraphMove) -> Result<(Self, u8), Error> {
        if mv.coin >= self.n || mv.other.is_some_and(|v| v >= self.n || v == mv.coin) {
            return Err(Error("topology move is outside the graph".into()));
        }
        let mut graph = self;
        if let Some(other) = mv.other {
            if graph.links[usize::from(mv.coin)] & (1 << other) == 0 {
                return Err(Error("topology link is already cut".into()));
            }
            graph.links[usize::from(mv.coin)] &= !(1 << other);
            graph.links[usize::from(other)] &= !(1 << mv.coin);
        } else {
            let count = &mut graph.ground[usize::from(mv.coin)];
            if *count == 0 {
                return Err(Error("coin has no ground link".into()));
            }
            *count -= 1;
        }
        let captured = u8::from(graph.degree(mv.coin) == Some(0))
            + u8::from(mv.other.is_some_and(|other| graph.degree(other) == Some(0)));
        if captured == 0 {
            return Ok((graph, 0));
        }
        let mut order = [0; MAX];
        let mut active = 0;
        for v in 0..graph.n {
            if graph.degree(v) != Some(0) {
                order[active] = v;
                active += 1;
            }
        }
        debug_assert_eq!(captured, graph.n - active as u8);
        Ok((graph.relabel(&order, active as u8), captured))
    }

    /// `branch_limit` bounds individualization work. A truncated result is
    /// still an exact labeled graph identity; it may miss isomorphic matches.
    /// Persistent canonical indexes must check `complete` before accepting it.
    pub fn canonicalize(self, branch_limit: u64) -> Canonical {
        let mut unseen = (1u32 << self.n) - 1;
        let mut components = [Labeling::EMPTY; MAX];
        let mut component_count = 0;
        let mut budget = Budget {
            used: 0,
            limit: branch_limit,
        };
        while unseen != 0 {
            let mut pending: u32 = 1 << unseen.trailing_zeros();
            let mut vertices = [0; MAX];
            let mut count = 0;
            while pending != 0 {
                let v = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                if unseen & (1 << v) == 0 {
                    continue;
                }
                unseen &= !(1 << v);
                vertices[count] = v as u8;
                count += 1;
                pending |= self.links[v] & unseen;
            }
            let component = self.relabel(&vertices, count as u8);
            let mut best = Labeling::initial(component);
            let colors = component.initial_colors();
            explore(component, colors, &mut best, &mut budget);
            for v in &mut best.order[..count] {
                *v = vertices[usize::from(*v)];
            }
            components[component_count] = best;
            component_count += 1;
        }
        components[..component_count].sort_unstable_by_key(|c| c.key);
        let mut order = [0; MAX];
        let mut count = 0;
        let mut complete = true;
        for component in &components[..component_count] {
            let n = usize::from(component.n);
            order[count..count + n].copy_from_slice(&component.order[..n]);
            count += n;
            complete &= component.complete;
        }
        Canonical {
            key: self.key(&order),
            order,
            coins: self.n,
            complete,
            branches: budget.used,
        }
    }

    fn relabel(self, order: &[u8; MAX], n: u8) -> Self {
        let mut links = [0; MAX];
        let mut ground = [0; MAX];
        for v in 0..usize::from(n) {
            ground[v] = self.ground[usize::from(order[v])];
            for w in 0..usize::from(n) {
                if self.links[usize::from(order[v])] & (1 << order[w]) != 0 {
                    links[v] |= 1 << w;
                }
            }
        }
        Self { n, links, ground }
    }
    fn key(self, order: &[u8; MAX]) -> GraphKey {
        let mut words = [0; 6];
        put_bits(&mut words, 0, 5, u64::from(self.n));
        for (v, &source) in order[..usize::from(self.n)].iter().enumerate() {
            put_bits(
                &mut words,
                5 + 3 * v,
                3,
                u64::from(self.ground[usize::from(source)]),
            );
        }
        let mut bit = 80;
        for v in 0..MAX {
            for w in v + 1..MAX {
                if w < usize::from(self.n)
                    && self.links[usize::from(order[v])] & (1 << order[w]) != 0
                {
                    put_bits(&mut words, bit, 1, 1);
                }
                bit += 1;
            }
        }
        GraphKey(words)
    }
    fn initial_colors(self) -> [u8; MAX] {
        let mut order = [0; MAX];
        for (v, slot) in order[..usize::from(self.n)].iter_mut().enumerate() {
            *slot = v as u8;
        }
        order[..usize::from(self.n)]
            .sort_unstable_by_key(|&v| (self.ground[usize::from(v)], self.degree(v).unwrap()));
        let mut colors = [0; MAX];
        let mut color = 0;
        for (i, &v) in order[..usize::from(self.n)].iter().enumerate() {
            if i > 0 {
                let previous = order[i - 1];
                if (self.ground[usize::from(v)], self.degree(v))
                    != (self.ground[usize::from(previous)], self.degree(previous))
                {
                    color += 1;
                }
            }
            colors[usize::from(v)] = color;
        }
        colors
    }
    fn refine(self, mut colors: [u8; MAX]) -> ([u8; MAX], u8) {
        loop {
            let mut signatures = [[0u8; 27]; MAX];
            let mut order = [0; MAX];
            for (v, slot) in order[..usize::from(self.n)].iter_mut().enumerate() {
                *slot = v as u8;
            }
            for v in 0..usize::from(self.n) {
                signatures[v][0] = colors[v];
                signatures[v][1] = self.ground[v];
                let mut row = self.links[v];
                while row != 0 {
                    let w = row.trailing_zeros() as usize;
                    row &= row - 1;
                    signatures[v][2 + usize::from(colors[w])] += 1;
                }
            }
            order[..usize::from(self.n)].sort_unstable_by_key(|&v| signatures[usize::from(v)]);
            let mut next = [0; MAX];
            let mut count = 0;
            for (i, &v) in order[..usize::from(self.n)].iter().enumerate() {
                if i > 0 && signatures[usize::from(v)] != signatures[usize::from(order[i - 1])] {
                    count += 1;
                }
                next[usize::from(v)] = count;
            }
            if next == colors {
                return (next, if self.n == 0 { 0 } else { count + 1 });
            }
            colors = next;
        }
    }
    fn twins(self, a: u8, b: u8) -> bool {
        self.ground[usize::from(a)] == self.ground[usize::from(b)]
            && self.links[usize::from(a)] & !(1 << b) == self.links[usize::from(b)] & !(1 << a)
    }
}

struct Budget {
    used: u64,
    limit: u64,
}
#[derive(Clone, Copy)]
struct Labeling {
    key: GraphKey,
    order: [u8; MAX],
    n: u8,
    complete: bool,
    has_leaf: bool,
}
impl Labeling {
    const EMPTY: Self = Self {
        key: GraphKey([0; 6]),
        order: [0; MAX],
        n: 0,
        complete: true,
        has_leaf: false,
    };
    fn initial(graph: Graph) -> Self {
        let mut order = [0; MAX];
        for (v, slot) in order[..usize::from(graph.n)].iter_mut().enumerate() {
            *slot = v as u8;
        }
        Self {
            key: graph.key(&order),
            order,
            n: graph.n,
            complete: true,
            has_leaf: false,
        }
    }
}
fn explore(graph: Graph, colors: [u8; MAX], best: &mut Labeling, budget: &mut Budget) {
    let (colors, count) = graph.refine(colors);
    let mut order = [0; MAX];
    for (v, slot) in order[..usize::from(graph.n)].iter_mut().enumerate() {
        *slot = v as u8;
    }
    order[..usize::from(graph.n)].sort_unstable_by_key(|v| colors[usize::from(*v)]);
    if count == graph.n {
        let key = graph.key(&order);
        if !best.has_leaf || key < best.key {
            best.key = key;
            best.order = order;
            best.has_leaf = true;
        }
        return;
    }
    let mut sizes = [0u8; MAX];
    for &color in &colors[..usize::from(graph.n)] {
        sizes[usize::from(color)] += 1;
    }
    let target = (0..count)
        .filter(|c| sizes[usize::from(*c)] > 1)
        .min_by_key(|c| (sizes[usize::from(*c)], *c))
        .expect("nondiscrete partition");
    let mut tried = 0u32;
    for vertex in 0..graph.n {
        if colors[usize::from(vertex)] != target {
            continue;
        }
        let mut earlier = tried;
        let mut twin = false;
        while earlier != 0 {
            let other = earlier.trailing_zeros() as u8;
            earlier &= earlier - 1;
            if graph.twins(vertex, other) {
                twin = true;
                break;
            }
        }
        if twin {
            continue;
        }
        if budget.used >= budget.limit {
            best.complete = false;
            return;
        }
        tried |= 1 << vertex;
        budget.used += 1;
        let mut child = colors;
        child[usize::from(vertex)] = count;
        explore(graph, child, best, budget);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Canonical {
    pub key: GraphKey,
    /// Canonical vertex -> vertex of the source graph; unused entries are zero.
    pub order: [u8; MAX],
    pub coins: u8,
    pub complete: bool,
    pub branches: u64,
}
impl Canonical {
    fn matches(&self, graph: Graph) -> bool {
        if self.coins != graph.n {
            return false;
        }
        let mut seen = 0u32;
        for &v in &self.order[..usize::from(self.coins)] {
            if v >= graph.n || seen & (1 << v) != 0 {
                return false;
            }
            seen |= 1 << v;
        }
        graph.key(&self.order) == self.key
    }
}

/// Retains the physical embedding only at search/playing boundaries.
pub(crate) struct Embedding {
    pub graph: Graph,
    pub boxes: [u8; MAX],
}
impl Embedding {
    fn from_position(position: Position) -> Self {
        Self::from_board(position.size(), position.drawn())
    }
    fn from_board(size: BoardSize, drawn: u64) -> Self {
        let mut boxes = [0; MAX];
        let mut adjacent = [0; 60];
        for b in 0..size.box_count() {
            boxes[usize::from(b)] = box_mask(size, b / size.side(), b % size.side());
        }
        for e in 0..size.edge_count() {
            adjacent[usize::from(e)] =
                adjacent_boxes(size, Move::from_index(e, size).expect("board edge"));
        }
        Self::build(
            size.box_count(),
            size.edge_mask() & !drawn,
            &boxes,
            &adjacent,
        )
    }
    pub fn new(geometry: &Geometry, drawn: u64) -> Self {
        Self::build(
            geometry.size.box_count(),
            geometry.all & !drawn,
            &geometry.boxes,
            &geometry.adjacent,
        )
    }
    fn build(
        box_count: u8,
        remaining: u64,
        box_masks: &[u64; MAX],
        adjacent_masks: &[u32; 60],
    ) -> Self {
        let mut boxes = [u8::MAX; MAX];
        let mut inverse = [u8::MAX; MAX];
        let mut n = 0u8;
        for b in 0..box_count {
            if box_masks[usize::from(b)] & remaining != 0 {
                boxes[usize::from(n)] = b;
                inverse[usize::from(b)] = n;
                n += 1;
            }
        }
        let mut links = [0; MAX];
        let mut ground = [0; MAX];
        let mut edges = remaining;
        while edges != 0 {
            let edge = edges.trailing_zeros() as usize;
            edges &= edges - 1;
            let adjacent = adjacent_masks[edge];
            let a = inverse[adjacent.trailing_zeros() as usize];
            if adjacent.count_ones() == 1 {
                ground[usize::from(a)] += 1;
            } else {
                let b = inverse[(adjacent & (adjacent - 1)).trailing_zeros() as usize];
                links[usize::from(a)] |= 1 << b;
                links[usize::from(b)] |= 1 << a;
            }
        }
        Self {
            graph: Graph { n, links, ground },
            boxes,
        }
    }
    pub fn canonical_boxes(&self, canonical: &Canonical) -> [u8; MAX] {
        let mut boxes = [u8::MAX; MAX];
        for (v, slot) in boxes[..usize::from(canonical.coins)].iter_mut().enumerate() {
            *slot = self.boxes[usize::from(canonical.order[v])];
        }
        boxes
    }
}

pub(crate) fn encode_move(geometry: &Geometry, edge: u8, boxes: &[u8; MAX]) -> u16 {
    let adjacent = geometry.adjacent[usize::from(edge)];
    let a = boxes
        .iter()
        .position(|b| *b == adjacent.trailing_zeros() as u8)
        .expect("active coin") as u8;
    let other = if adjacent.count_ones() == 1 {
        None
    } else {
        Some(
            boxes
                .iter()
                .position(|b| *b == (adjacent & (adjacent - 1)).trailing_zeros() as u8)
                .expect("active neighbor") as u8,
        )
    };
    GraphMove { coin: a, other }.code()
}
pub(crate) fn decode_move(
    geometry: &Geometry,
    drawn: u64,
    code: u16,
    boxes: &[u8; MAX],
) -> Option<u8> {
    let mv = GraphMove::from_code(code)?;
    let a = *boxes.get(usize::from(mv.coin))?;
    if a == u8::MAX {
        return None;
    }
    let mut candidates = geometry.boxes[usize::from(a)] & !drawn;
    if let Some(other) = mv.other {
        let b = *boxes.get(usize::from(other))?;
        if b == u8::MAX {
            return None;
        }
        candidates &= geometry.boxes[usize::from(b)];
    } else {
        let mut interior = 0;
        let mut remaining = candidates;
        while remaining != 0 {
            let e = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            if geometry.adjacent[e].count_ones() != 1 {
                interior |= 1 << e;
            }
        }
        candidates &= !interior;
    }
    (candidates != 0).then(|| candidates.trailing_zeros() as u8)
}

/// Return a legal physical edge realizing a canonical graph action.
pub fn physical_move(position: Position, canonical: &Canonical, mv: GraphMove) -> Option<Move> {
    let embedding = Embedding::from_position(position);
    if !canonical.matches(embedding.graph)
        || mv.coin >= canonical.coins
        || mv
            .other
            .is_some_and(|v| v >= canonical.coins || v == mv.coin)
    {
        return None;
    }
    let boxes = embedding.canonical_boxes(canonical);
    let mut target = 1 << boxes[usize::from(mv.coin)];
    if let Some(other) = mv.other {
        target |= 1 << boxes[usize::from(other)];
    }
    position
        .legal_moves()
        .find(|edge| adjacent_boxes(position.size(), *edge) == target)
}

/// Return a legal physical move for an action indexed in Graph::from_position
/// order. Reduced-table probes and capture prefixes return actions this way.
pub fn physical_action(position: Position, action: GraphMove) -> Option<Move> {
    let graph = Graph::from_position(position);
    physical_move(position, &graph.representative(), action)
}

/// Map each distinct canonical graph action to one physical edge. Parallel
/// boundary edges are interchangeable and appear only once. One scan of the
/// undrawn edges builds the complete mapping; symmetry tables are unnecessary.
pub fn physical_actions(
    size: BoardSize,
    drawn: u64,
    canonical: &Canonical,
) -> Result<Vec<(GraphMove, Move)>, Error> {
    if drawn & !size.edge_mask() != 0 {
        return Err(Error::new("position contains edges outside the board"));
    }
    let embedding = Embedding::from_board(size, drawn);
    if !canonical.matches(embedding.graph) {
        return Err(Error::new("canonical graph does not match physical board"));
    }
    let boxes = embedding.canonical_boxes(canonical);
    let mut inverse = [u8::MAX; MAX];
    for (v, &b) in boxes[..usize::from(canonical.coins)].iter().enumerate() {
        inverse[usize::from(b)] = v as u8;
    }
    let mut edges = [u8::MAX; 26 * 26];
    let mut remaining = size.edge_mask() & !drawn;
    while remaining != 0 {
        let index = remaining.trailing_zeros() as u8;
        remaining &= remaining - 1;
        let adjacent = adjacent_boxes(size, Move::from_index(index, size)?);
        let mut a = inverse[adjacent.trailing_zeros() as usize];
        let other = if adjacent.count_ones() == 1 {
            None
        } else {
            let mut b = inverse[(adjacent & (adjacent - 1)).trailing_zeros() as usize];
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
            Some(b)
        };
        let code = usize::from(GraphMove { coin: a, other }.code());
        if edges[code] == u8::MAX {
            edges[code] = index;
        }
    }
    canonical
        .key
        .graph()?
        .moves()
        .into_iter()
        .map(|action| {
            let index = edges[usize::from(action.code())];
            if index == u8::MAX {
                return Err(Error::new("graph action has no physical edge"));
            }
            Ok((action, Move::from_index(index, size)?))
        })
        .collect()
}
