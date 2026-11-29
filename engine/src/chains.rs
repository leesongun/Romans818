//! Exact isolated-path policies and capture prefixes. Prefixes stop before
//! handouts and do not commit to a control decision at a junction.
use crate::geometry::Geometry;

#[derive(Clone, Copy, Debug)]
pub(crate) struct CaptureChain {
    pub edges: u64,
    pub coins: u32,
    pub boxes: u8,
    pub handout: Option<u8>,
    pub capture: u8,
    pub offer: Option<u8>,
}

pub(crate) struct ForcedPrefix {
    pub drawn: u64,
    pub captures: u8,
    pub first: u8,
    pub threats: u32,
    pub junctions: u32,
}

/// Physical implementation of topology::capture::normalize. Updating fixed
/// box degrees avoids relabeling a graph after every capture in playing search.
pub(crate) fn prefix(geometry: &Geometry, mut drawn: u64) -> Option<ForcedPrefix> {
    let mut degree = [0u8; 25];
    let mut threats = 0u32;
    let mut junctions = 0u32;
    for b in 0..geometry.size.box_count() {
        degree[usize::from(b)] = (geometry.boxes[usize::from(b)] & !drawn).count_ones() as u8;
        if degree[usize::from(b)] == 1 {
            threats |= 1 << b;
        }
        if degree[usize::from(b)] > 2 {
            junctions |= 1 << b;
        }
    }
    let mut first = None;
    let mut captures = 0;
    loop {
        let mut candidates = threats;
        let mut forced = None;
        while candidates != 0 {
            let start = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            let capture = (geometry.boxes[start] & !drawn).trailing_zeros() as u8;
            let mut current = start;
            let mut previous = None;
            let mut length = 0;
            let closed = loop {
                length += 1;
                if previous.is_some() && degree[current] == 1 {
                    break true;
                }
                let edges = geometry.boxes[current]
                    & !drawn
                    & !previous.map(|edge| 1u64 << edge).unwrap_or(0);
                debug_assert!(edges != 0);
                let edge = edges.trailing_zeros() as usize;
                let neighbor = geometry.adjacent[edge] & !(1 << current);
                if neighbor == 0 {
                    break false;
                }
                let next = neighbor.trailing_zeros() as usize;
                if degree[next] >= 3 {
                    break false;
                }
                previous = Some(edge);
                current = next;
            };
            if (closed && length != 4) || (!closed && length != 2) {
                forced = Some(capture);
                break;
            }
        }
        let Some(edge) = forced else {
            break;
        };
        first.get_or_insert(edge);
        drawn |= 1 << edge;
        let mut adjacent = geometry.adjacent[usize::from(edge)];
        while adjacent != 0 {
            let b = adjacent.trailing_zeros() as usize;
            adjacent &= adjacent - 1;
            degree[b] -= 1;
            if degree[b] < 3 {
                junctions &= !(1 << b);
            }
            if degree[b] == 0 {
                captures += 1;
            }
            if degree[b] == 1 {
                threats |= 1 << b;
            } else {
                threats &= !(1 << b);
            }
        }
    }
    Some(ForcedPrefix {
        drawn,
        captures,
        first: first?,
        threats,
        junctions,
    })
}

/// Select one connected component with degree at most two and an available
/// capture. A path has either one ground exit (two-box handout) or none
/// (four-box handout). Unopened paths/loops and all junctions are left alone.
pub(crate) fn find(geometry: &Geometry, drawn: u64) -> Option<CaptureChain> {
    let remaining = geometry.all & !drawn;
    let mut unseen = 0u32;
    let mut degree = [0; 25];
    let mut capturable = 0;
    for b in 0..geometry.size.box_count() {
        degree[usize::from(b)] = (geometry.boxes[usize::from(b)] & remaining).count_ones();
        if degree[usize::from(b)] != 0 {
            unseen |= 1 << b;
        }
        if degree[usize::from(b)] == 1 {
            capturable |= 1 << b;
        }
    }
    if !degree[..usize::from(geometry.size.box_count())].contains(&1) {
        return None;
    }
    while unseen != 0 {
        let mut pending = 1u32 << unseen.trailing_zeros();
        let mut edges = 0;
        let mut coins = 0;
        let mut boxes = 0;
        let mut ground = 0;
        let mut path = true;
        let mut capture = None;
        while pending != 0 {
            let b = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if unseen & (1 << b) == 0 {
                continue;
            }
            unseen &= !(1 << b);
            coins |= 1 << b;
            boxes += 1;
            path &= degree[b] <= 2;
            let mut missing = geometry.boxes[b] & remaining;
            edges |= missing;
            if degree[b] == 1 {
                capture = Some(missing.trailing_zeros() as u8);
            }
            while missing != 0 {
                let e = missing.trailing_zeros() as usize;
                missing &= missing - 1;
                let adjacent = geometry.adjacent[e];
                if adjacent.count_ones() == 1 {
                    ground += 1;
                }
                pending |= adjacent & unseen;
            }
        }
        let Some(capture) = capture.filter(|_| path && ground <= 1) else {
            continue;
        };
        let k = if ground == 1 { 2 } else { 4 };
        // A capture elsewhere can change the residual control decision. For
        // example, taking a pendant box at a junction may expose a closed
        // long chain. Resolve those alternatives in ordinary search first.
        // Components too short for any handout contain only forced captures
        // and can be safely collected regardless of captures elsewhere.
        if boxes >= k && capturable & !coins != 0 {
            continue;
        }
        let handout = (boxes >= k).then_some(k);
        let offer = if boxes == k {
            let mut missing = edges;
            let mut offer = None;
            while missing != 0 {
                let e = missing.trailing_zeros() as u8;
                missing &= missing - 1;
                if geometry.captures(drawn, e) == 0 {
                    offer = Some(e);
                    break;
                }
            }
            // A two-box half-open path has a boundary cut; a four-box path
            // without ground has a central cut producing two double captures.
            debug_assert!(offer.is_some());
            offer
        } else {
            None
        };
        return Some(CaptureChain {
            edges,
            coins,
            boxes,
            handout,
            capture,
            offer,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BoardSize,
        topology::{Graph, capture},
    };
    #[test]
    fn physical_prefix_matches_graph_normalization_and_keeps_threats_current() {
        let mut random = 818u64;
        for side in [2, 3, 5] {
            let size = BoardSize::new(side).unwrap();
            let geometry = Geometry::new(size);
            let count = if side == 2 {
                size.edge_mask() + 1
            } else {
                1000
            };
            for ordinal in 0..count {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let drawn = if side == 2 {
                    ordinal
                } else {
                    random & size.edge_mask()
                };
                let graph = capture::normalize(Graph::from_drawn(size, drawn).unwrap());
                match prefix(&geometry, drawn) {
                    Some(physical) => {
                        assert_eq!(physical.captures, graph.captures);
                        assert_eq!(
                            Graph::from_drawn(size, physical.drawn).unwrap(),
                            graph.graph
                        );
                        assert_eq!(physical.threats, geometry.threats(physical.drawn));
                        assert_eq!(physical.junctions, geometry.junctions(physical.drawn));
                        assert!(geometry.captures(drawn, physical.first) > 0);
                    }
                    None => assert_eq!(graph.captures, 0),
                }
            }
        }
    }
}
