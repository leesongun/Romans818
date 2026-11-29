//! Lossless abstraction of positions whose live boxes have degree at most two.
//! Ground exits are endpoints, not connections between separate components.
//! A component is a path with zero, one or two ground exits, or a cycle.
//! Every edge cut is represented, including short-chain openings and handouts.
use crate::geometry::Geometry;

const CLOSED: u8 = 0;
const HALF: u8 = 1;
const OPEN: u8 = 2;
const LOOP: u8 = 3;

/// Sorted component codes: four kinds for each length in 1..=25. Captured
/// boxes disappear; a live path with no ground exits has at least two boxes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct State {
    parts: [u8; 25],
    len: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct Cut {
    pub child: State,
    pub captures: u8,
}
impl Cut {
    pub const EMPTY: Self = Self {
        child: State {
            parts: [0; 25],
            len: 0,
        },
        captures: 0,
    };
}

// Number of multisets of the first `kind` codes with total length <= capacity.
// All four-coloured partitions through 25 boxes fit in 27 bits (77,861,272).
// Invalid path lengths are harmless unused ranks. This gives an injective
// identity without hashing or a second allocation outside the search budget.
const fn rank_counts() -> [[u32; 26]; 101] {
    let mut ways = [[1; 26]; 101];
    let mut code = 0;
    while code < 100 {
        let weight = code / 4 + 1;
        let mut capacity = 0;
        while capacity <= 25 {
            ways[code + 1][capacity] = ways[code][capacity];
            if capacity >= weight {
                ways[code + 1][capacity] += ways[code + 1][capacity - weight];
            }
            capacity += 1;
        }
        code += 1;
    }
    ways
}
const RANK_COUNTS: [[u32; 26]; 101] = rank_counts();

impl State {
    pub fn recognize(geometry: &Geometry, drawn: u64) -> Option<Self> {
        let remaining = geometry.all & !drawn;
        let mut unseen = 0u32;
        let mut degrees = [0u8; 25];
        for b in 0..geometry.size.box_count() {
            let degree = (geometry.boxes[usize::from(b)] & remaining).count_ones() as u8;
            if degree > 2 {
                return None;
            }
            degrees[usize::from(b)] = degree;
            if degree != 0 {
                unseen |= 1 << b;
            }
        }
        let mut state = Self::default();
        while unseen != 0 {
            let mut pending = 1u32 << unseen.trailing_zeros();
            let mut length = 0;
            let mut ground = 0;
            let mut ends = 0;
            while pending != 0 {
                let b = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                if unseen & (1 << b) == 0 {
                    continue;
                }
                unseen &= !(1 << b);
                length += 1;
                ends += u8::from(degrees[b] == 1);
                let mut edges = geometry.boxes[b] & remaining;
                while edges != 0 {
                    let e = edges.trailing_zeros() as usize;
                    edges &= edges - 1;
                    let adjacent = geometry.adjacent[e];
                    ground += u8::from(adjacent.count_ones() == 1);
                    pending |= adjacent & unseen;
                }
            }
            let kind = match (ground, ends) {
                (2, 0) => CLOSED,
                (1, 1) => HALF,
                (0, 2) if length >= 2 => OPEN,
                (0, 0) if length >= 4 && length % 2 == 0 => LOOP,
                _ => return None,
            };
            state.insert(kind, length);
        }
        Some(state)
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Physical geometric keys use at most 60 bits. Bit 63 assigns these exact
    /// component identities a disjoint namespace in the same bounded table.
    pub fn key(self) -> u64 {
        let mut rank = 0;
        let mut capacity = 25;
        for &code in self.parts[..usize::from(self.len)].iter().rev() {
            rank += RANK_COUNTS[usize::from(code)][capacity];
            capacity -= usize::from(code / 4 + 1);
        }
        (1 << 63) | u64::from(rank)
    }

    fn insert(&mut self, kind: u8, length: u8) {
        debug_assert!(length > 0 && length <= 25);
        let code = 4 * (length - 1) + kind;
        let mut at = usize::from(self.len);
        while at > 0 && self.parts[at - 1] > code {
            self.parts[at] = self.parts[at - 1];
            at -= 1;
        }
        self.parts[at] = code;
        self.len += 1;
    }

    fn without(self, at: usize) -> Self {
        let mut state = self;
        state.len -= 1;
        state
            .parts
            .copy_within(at + 1..usize::from(self.len) + 1, at);
        state.parts[usize::from(state.len)] = 0;
        state
    }

    /// At most 50 missing edges fit in a degree-two 25-box position. Symmetric
    /// cuts and equal components share a successor; no distinct action is lost.
    pub fn cuts(self, output: &mut [Cut; 50]) -> usize {
        let mut count = 0;
        let mut add = |child, captures| {
            output[count] = Cut { child, captures };
            count += 1;
        };
        for (at, &code) in self.parts[..usize::from(self.len)].iter().enumerate() {
            if at > 0 && self.parts[at - 1] == code {
                continue;
            }
            let kind = code % 4;
            let length = code / 4 + 1;
            let rest = self.without(at);
            match kind {
                CLOSED => {
                    let mut child = rest;
                    child.insert(HALF, length);
                    add(child, 0);
                    for split in 1..=length / 2 {
                        let mut child = rest;
                        child.insert(HALF, split);
                        child.insert(HALF, length - split);
                        add(child, 0);
                    }
                }
                HALF => {
                    let mut child = rest;
                    if length > 1 {
                        child.insert(HALF, length - 1);
                    }
                    add(child, 1);
                    if length > 1 {
                        let mut child = rest;
                        child.insert(OPEN, length);
                        add(child, 0);
                    }
                    for split in 2..length {
                        let mut child = rest;
                        child.insert(OPEN, split);
                        child.insert(HALF, length - split);
                        add(child, 0);
                    }
                }
                OPEN => {
                    let mut child = rest;
                    if length > 2 {
                        child.insert(OPEN, length - 1);
                    }
                    add(child, if length == 2 { 2 } else { 1 });
                    for split in 2..=length / 2 {
                        let mut child = rest;
                        child.insert(OPEN, split);
                        child.insert(OPEN, length - split);
                        add(child, 0);
                    }
                }
                LOOP => {
                    let mut child = rest;
                    child.insert(OPEN, length);
                    add(child, 0);
                }
                _ => unreachable!(),
            }
        }
        count
    }

    pub fn realize(geometry: &Geometry, drawn: u64, cut: Cut) -> Option<u8> {
        let mut available = geometry.all & !drawn;
        while available != 0 {
            let edge = available.trailing_zeros() as u8;
            available &= available - 1;
            if geometry.captures(drawn, edge) == cut.captures
                && Self::recognize(geometry, drawn | (1 << edge)) == Some(cut.child)
            {
                return Some(edge);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardSize;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn every_small_physical_cut_and_abstract_cut_correspond() {
        for side in [1, 2, 3, 5] {
            let size = BoardSize::new(side).unwrap();
            let geometry = Geometry::new(size);
            let mut random = 818u64;
            let samples = if side <= 2 {
                size.edge_mask() + 1
            } else {
                6000
            };
            let mut recognized = 0;
            for ordinal in 0..samples {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let drawn = if side <= 2 {
                    ordinal
                } else {
                    // Sparse missing edges exercise disconnected paths, all
                    // four path/loop forms, and competing captures.
                    size.edge_mask() & !(random & random.rotate_left(19))
                };
                let Some(state) = State::recognize(&geometry, drawn) else {
                    continue;
                };
                recognized += 1;
                let mut physical = HashSet::new();
                let mut available = size.edge_mask() & !drawn;
                while available != 0 {
                    let edge = available.trailing_zeros() as u8;
                    available &= available - 1;
                    let child = State::recognize(&geometry, drawn | (1 << edge)).unwrap();
                    physical.insert((child, geometry.captures(drawn, edge)));
                }
                let mut cuts = [Cut::EMPTY; 50];
                let count = state.cuts(&mut cuts);
                let abstract_cuts: HashSet<_> = cuts[..count]
                    .iter()
                    .map(|cut| (cut.child, cut.captures))
                    .collect();
                assert_eq!(physical, abstract_cuts, "{side}x{side}: {drawn:x}");
                for cut in &cuts[..count] {
                    assert!(State::realize(&geometry, drawn, *cut).is_some());
                }
            }
            assert!(recognized > 10);
        }
    }

    #[test]
    fn component_ranks_distinguish_multisets_and_the_physical_namespace() {
        assert_eq!(RANK_COUNTS[100][25], 77_861_272);
        fn enumerate(state: State, capacity: u8, first: u8, keys: &mut HashMap<u64, State>) {
            assert!(state.key() > (1 << 60));
            assert_eq!(keys.insert(state.key(), state), None);
            for code in first..4 * capacity {
                let length = code / 4 + 1;
                let mut child = state;
                child.insert(code % 4, length);
                enumerate(child, capacity - length, code, keys);
            }
        }
        let mut keys = HashMap::new();
        enumerate(State::default(), 9, 0, &mut keys);
        assert_eq!(keys.len(), 9_990);
    }
}
