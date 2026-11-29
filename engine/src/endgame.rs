//! Exact evaluation of closed long chains/loops and recognized opened paths.
//! Unresolved junctions and alternative captures stay in general search.
//!
//! For component C of length n, the responder either takes all n boxes or
//! retains control by handing out k boxes (2 on a chain, 4 on a loop).
//! See Allcock, Best play in Dots & Boxes endgames, section 2:
//! https://arxiv.org/html/1811.10747v2
use crate::{Move, Position};
use crate::{chains, geometry::Geometry};

pub(crate) mod components;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentKind {
    Chain,
    Loop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Component {
    pub kind: ComponentKind,
    pub boxes: u8,
    pub(crate) edges: u64,
}

#[derive(Clone, Debug)]
pub struct EndgameEvaluation {
    /// Exact future box margin for the player who must open a component.
    pub value: i16,
    pub best_move: Move,
    pub components: Vec<Component>,
}

#[derive(Clone, Copy, Debug)]
pub struct OpenedEvaluation {
    pub value: i16,
    pub best_move: Move,
    pub reduced_boxes: u8,
}

/// Prove an opened capture ending only when its residual game is itself fully
/// recognized. Junctions and unresolved alternative captures return `None`.
pub fn evaluate_opened(position: Position) -> Option<OpenedEvaluation> {
    solve_opened(&Geometry::new(position.size()), position.drawn())
}
pub(crate) fn solve_opened(geometry: &Geometry, drawn: u64) -> Option<OpenedEvaluation> {
    let mut capture = false;
    for &edges in &geometry.boxes[..usize::from(geometry.size.box_count())] {
        let degree = (edges & !drawn).count_ones();
        // Isolated-path removal cannot change a separate junction. Such a
        // residual game will never reach this oracle's closed-component base.
        if degree > 2 {
            return None;
        }
        capture |= degree == 1;
    }
    if !capture {
        return None;
    }
    let (value, best, reduced_boxes) = opened_value(geometry, drawn)?;
    Some(OpenedEvaluation {
        value,
        best_move: geometry.moves[usize::from(best?)],
        reduced_boxes,
    })
}
fn opened_value(geometry: &Geometry, drawn: u64) -> Option<(i16, Option<u8>, u8)> {
    if drawn == geometry.all {
        return Some((0, None, 0));
    }
    if let Some(closed) = solve(geometry, drawn) {
        return Some((
            closed.value,
            Some(closed.best_move.index(geometry.size).expect("endgame move")),
            0,
        ));
    }
    let chain = chains::find(geometry, drawn)?;
    let (rest, _, boxes) = opened_value(geometry, drawn | chain.edges)?;
    let take = i16::from(chain.boxes) + rest;
    let offer = chain
        .handout
        .map(|k| i16::from(chain.boxes) - 2 * i16::from(k) - rest);
    let keep = offer.is_some_and(|value| value > take);
    Some((
        if keep {
            offer.expect("available handout")
        } else {
            take
        },
        Some(if keep {
            chain.offer.unwrap_or(chain.capture)
        } else {
            chain.capture
        }),
        boxes + chain.boxes,
    ))
}

pub fn evaluate(position: Position) -> Option<EndgameEvaluation> {
    let geometry = Geometry::new(position.size());
    solve(&geometry, position.drawn())
}

pub(crate) fn solve(geometry: &Geometry, drawn: u64) -> Option<EndgameEvaluation> {
    let remaining = geometry.all & !drawn;
    if remaining == 0 {
        return None;
    }
    let mut unseen = 0u32;
    for b in 0..geometry.size.box_count() {
        let missing = geometry.boxes[b as usize] & remaining;
        if missing == 0 {
            continue;
        }
        if missing.count_ones() != 2 {
            return None;
        }
        unseen |= 1 << b;
    }
    let mut components = Vec::with_capacity(8);
    while unseen != 0 {
        let mut pending: u32 = 1 << unseen.trailing_zeros();
        let mut edges = 0;
        let mut boxes = 0;
        let mut ends = 0;
        while pending != 0 {
            let b = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if unseen & (1 << b) == 0 {
                continue;
            }
            unseen &= !(1 << b);
            boxes += 1;
            let mut missing = geometry.boxes[b] & remaining;
            edges |= missing;
            while missing != 0 {
                let e = missing.trailing_zeros() as usize;
                missing &= missing - 1;
                let adjacent = geometry.adjacent[e];
                if adjacent.count_ones() == 1 {
                    ends += 1;
                }
                pending |= adjacent & unseen;
            }
        }
        let kind = match ends {
            2 if boxes >= 3 => ComponentKind::Chain,
            0 if boxes >= 4 && boxes % 2 == 0 => ComponentKind::Loop,
            _ => return None,
        };
        components.push(Component { kind, boxes, edges });
    }

    // At most eight disjoint long components fit on a 25-box board. A subset
    // DP is small, transparent, and easy to verify against the full game tree.
    let count = 1usize << components.len();
    let mut values = vec![0i16; count];
    let mut best_component = 0;
    for subset in 1..count {
        let mut best = i16::MIN;
        for (i, component) in components.iter().enumerate() {
            if subset & (1 << i) == 0 {
                continue;
            }
            let rest = values[subset ^ (1 << i)];
            let length = i16::from(component.boxes);
            let handout = match component.kind {
                ComponentKind::Chain => 2,
                ComponentKind::Loop => 4,
            };
            let take_all = -length - rest;
            let keep_control = 2 * handout - length + rest;
            let value = take_all.min(keep_control);
            if value > best {
                best = value;
                if subset == count - 1 {
                    best_component = i;
                }
            }
        }
        values[subset] = best;
    }
    let edge = components[best_component].edges.trailing_zeros() as usize;
    Some(EndgameEvaluation {
        value: values[count - 1],
        best_move: geometry.moves[edge],
        components,
    })
}
