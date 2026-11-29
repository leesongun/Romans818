use crate::board::{adjacent_boxes, box_mask};
use crate::{BoardSize, Move};

mod corners;

/// Byte lookup tables implement all eight geometric transforms without large
/// canonical-position maps or per-node allocation.
pub(crate) struct Geometry {
    pub size: BoardSize,
    pub all: u64,
    pub boxes: [u64; 25],
    pub adjacent: [u32; 60],
    pub moves: [Move; 60],
    pub radius: [u8; 60],
    perms: [[u8; 60]; 8],
    inverse: [[u8; 60]; 8],
    transforms: Vec<u64>,
    chunks: usize,
    corners: [(u64, u64); 4],
    corner_representatives: [u8; 60],
    corner_permutations: [[u8; 16]; 8],
    corner_masks: [u64; 16],
}

impl Geometry {
    pub fn new(size: BoardSize) -> Self {
        let chunks = usize::from(size.edge_count()).div_ceil(8);
        let mut result = Self {
            size,
            all: size.edge_mask(),
            boxes: [0; 25],
            adjacent: [0; 60],
            moves: [Move::at(0, 1); 60],
            radius: [0; 60],
            perms: [[0; 60]; 8],
            inverse: [[0; 60]; 8],
            transforms: vec![0; 8 * chunks * 256],
            chunks,
            corners: [(0, 0); 4],
            corner_representatives: std::array::from_fn(|edge| edge as u8),
            corner_permutations: [[0; 16]; 8],
            corner_masks: [0; 16],
        };
        for b in 0..size.box_count() {
            result.boxes[b as usize] = box_mask(size, b / size.side(), b % size.side());
        }
        for index in 0..size.edge_count() {
            let mv = Move::from_index(index, size).expect("geometry index");
            result.moves[index as usize] = mv;
            let row = mv.row().abs_diff(size.side());
            let col = mv.column().abs_diff(size.side());
            result.radius[index as usize] = row * row + col * col;
            result.adjacent[index as usize] = adjacent_boxes(size, mv);
            for symmetry in 0..8 {
                let (mut row, mut col) = (mv.row(), mv.column());
                if symmetry >= 4 {
                    col = 2 * size.side() - col;
                }
                for _ in 0..symmetry % 4 {
                    (row, col) = (col, 2 * size.side() - row);
                }
                let mapped = Move::at(row, col).index(size).expect("transformed edge");
                result.perms[symmetry][index as usize] = mapped;
                result.inverse[symmetry][mapped as usize] = index;
            }
        }
        for symmetry in 0..8 {
            for chunk in 0..chunks {
                let base = (symmetry * chunks + chunk) * 256;
                for byte in 1usize..256 {
                    let index = chunk * 8 + byte.trailing_zeros() as usize;
                    let bit = if index < usize::from(size.edge_count()) {
                        1 << result.perms[symmetry][index]
                    } else {
                        0
                    };
                    result.transforms[base + byte] =
                        result.transforms[base + (byte & (byte - 1))] | bit;
                }
            }
        }
        if size.side() > 1 {
            let last = 2 * size.side();
            for (i, (horizontal, vertical)) in [
                (Move::at(0, 1), Move::at(1, 0)),
                (Move::at(0, last - 1), Move::at(1, last)),
                (Move::at(last, 1), Move::at(last - 1, 0)),
                (Move::at(last, last - 1), Move::at(last - 1, last)),
            ]
            .into_iter()
            .enumerate()
            {
                let a = horizontal.index(size).expect("corner edge");
                let b = vertical.index(size).expect("corner edge");
                let (low, high) = (a.min(b), a.max(b));
                result.corners[i] = ((1 << low) | (1 << high), 1 << high);
                result.corner_representatives[usize::from(high)] = low;
            }
            for bits in 1..16usize {
                let corner = bits.trailing_zeros() as usize;
                result.corner_masks[bits] =
                    result.corner_masks[bits & (bits - 1)] | result.corners[corner].0;
                for symmetry in 0..8 {
                    let edge = result.corners[corner].0.trailing_zeros() as usize;
                    let mapped = result.perms[symmetry][edge];
                    let destination = result
                        .corners
                        .iter()
                        .position(|&(pair, _)| pair & (1 << mapped) != 0)
                        .expect("transformed corner");
                    result.corner_permutations[symmetry][bits] = result.corner_permutations
                        [symmetry][bits & (bits - 1)]
                        | (1 << destination);
                }
            }
        }
        result
    }
    pub fn transform(&self, drawn: u64, symmetry: usize) -> u64 {
        let mut result = 0;
        for chunk in 0..self.chunks {
            result |= self.transforms
                [(symmetry * self.chunks + chunk) * 256 + ((drawn >> (chunk * 8)) & 255) as usize];
        }
        result
    }
    pub fn canonical(&self, drawn: u64) -> (u64, usize) {
        let mut best = (drawn, 0);
        for symmetry in 1..8 {
            let mapped = self.transform(drawn, symmetry);
            if mapped < best.0 {
                best = (mapped, symmetry);
            }
        }
        best
    }
    pub fn map_move(&self, index: u8, symmetry: usize) -> u8 {
        self.perms[symmetry][index as usize]
    }
    pub fn unmap_move(&self, index: u8, symmetry: usize) -> u8 {
        self.inverse[symmetry][index as usize]
    }
    pub fn captures(&self, drawn: u64, edge: u8) -> u8 {
        let next = drawn | (1 << edge);
        let mut adjacent = self.adjacent[edge as usize];
        let mut count = 0;
        while adjacent != 0 {
            let b = adjacent.trailing_zeros() as usize;
            adjacent &= adjacent - 1;
            if next & self.boxes[b] == self.boxes[b] {
                count += 1;
            }
        }
        count
    }

    pub fn threats(&self, drawn: u64) -> u32 {
        self.boxes[..usize::from(self.size.box_count())]
            .iter()
            .enumerate()
            .fold(0, |mask, (b, &edges)| {
                mask | if (edges & !drawn).is_power_of_two() {
                    1 << b
                } else {
                    0
                }
            })
    }

    pub fn junctions(&self, drawn: u64) -> u32 {
        self.boxes[..usize::from(self.size.box_count())]
            .iter()
            .enumerate()
            .fold(0, |mask, (b, &edges)| {
                mask | if (edges & !drawn).count_ones() > 2 {
                    1 << b
                } else {
                    0
                }
            })
    }

    /// A noncapturing move is safe precisely when every adjacent live box has
    /// at least three missing sides before it. Captures are never safe moves.
    pub fn has_safe(&self, drawn: u64, junctions: u32) -> bool {
        let mut available = self.all & !drawn;
        while available != 0 {
            let edge = available.trailing_zeros() as usize;
            available &= available - 1;
            if self.adjacent[edge] & !junctions == 0 {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Player, Position, SearchLimits, Searcher};

    #[test]
    fn safe_move_mask_matches_rule_previews_even_with_existing_captures() {
        for side in [1, 2, 5] {
            let size = BoardSize::new(side).unwrap();
            let geometry = Geometry::new(size);
            let samples = if side <= 2 {
                size.edge_mask() + 1
            } else {
                1000
            };
            let mut random = 818u64;
            for ordinal in 0..samples {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let drawn = if side <= 2 {
                    ordinal
                } else {
                    random & size.edge_mask()
                };
                let completed = geometry.boxes[..usize::from(size.box_count())]
                    .iter()
                    .filter(|&&mask| mask & drawn == mask)
                    .count() as u8;
                let p = Position::from_parts(size, drawn, [completed, 0], Player::Zero).unwrap();
                let safe = p.legal_moves().any(|mv| {
                    if p.preview(mv).unwrap().captures() > 0 {
                        return false;
                    }
                    let mut child = p;
                    child.play(mv).unwrap();
                    child.legal_moves().all(|reply| {
                        child.preview(reply).unwrap().captures()
                            <= p.preview(reply).unwrap().captures()
                    })
                });
                assert_eq!(
                    geometry.has_safe(drawn, geometry.junctions(drawn)),
                    safe,
                    "{side}: {drawn:x}"
                );
            }
        }
    }

    #[test]
    fn all_symmetries_preserve_boxes_captures_and_move_inverses() {
        let mut random = 0x8185_4841_524b;
        for side in 1..=5 {
            let size = BoardSize::new(side).unwrap();
            let geometry = Geometry::new(size);
            for symmetry in 0..8 {
                let mut mapped = 0;
                for e in 0..size.edge_count() {
                    let transformed = geometry.map_move(e, symmetry);
                    mapped |= 1u64 << transformed;
                    assert_eq!(geometry.unmap_move(transformed, symmetry), e);
                    assert_eq!(
                        geometry.radius[usize::from(transformed)],
                        geometry.radius[usize::from(e)]
                    );
                }
                assert_eq!(mapped, size.edge_mask());
            }
            for _ in 0..30 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let drawn = random & size.edge_mask();
                let canonical = geometry.canonical(drawn).0;
                for symmetry in 0..8 {
                    let transformed = geometry.transform(drawn, symmetry);
                    assert_eq!(geometry.canonical(transformed).0, canonical);
                    for e in 0..size.edge_count() {
                        if drawn & (1 << e) == 0 {
                            assert_eq!(
                                geometry.captures(drawn, e),
                                geometry.captures(transformed, geometry.map_move(e, symmetry))
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cached_canonical_moves_are_legal_and_optimal_on_every_orientation() {
        let size = BoardSize::FIVE;
        let geometry = Geometry::new(size);
        let drawn = size.edge_mask()
            ^ ((1 << 0) | (1 << 4) | (1 << 8) | (1 << 21) | (1 << 25) | (1 << 31) | (1 << 34));
        let completed = geometry.boxes[..25]
            .iter()
            .filter(|&&mask| mask & drawn == mask)
            .count() as u8;
        let mut search = Searcher::new(size, 1024 * 1024).unwrap();
        let limits = SearchLimits {
            time: None,
            nodes: None,
            depth: 60,
            cancel: None,
        };
        let mut value = None;
        for symmetry in 0..8 {
            let p = Position::from_parts(
                size,
                geometry.transform(drawn, symmetry),
                [completed, 0],
                Player::Zero,
            )
            .unwrap();
            let analysis = search.analyze(p, limits.clone()).unwrap();
            assert!(analysis.exact);
            if let Some(value) = value {
                assert_eq!(analysis.value, value);
            }
            value = Some(analysis.value);
            let mv = analysis.best_move.unwrap();
            let mut next = p;
            let captured = next.play(mv).unwrap().captures();
            let child = search.analyze(next, limits.clone()).unwrap();
            assert!(child.exact);
            let achieved = if captured > 0 {
                i16::from(captured) + child.value
            } else {
                -child.value
            };
            assert_eq!(achieved, analysis.value);
        }
    }
}
