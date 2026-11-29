//! Inexpensive, deterministic frontier estimates. None of these estimates is a
//! full-game bound. Search must retain `full = false` at every heuristic leaf.
use crate::{StopReason, chains, endgame, geometry::Geometry};
pub mod linear;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Evaluation {
    #[default]
    Neutral,
    Tactical,
    Playout,
    /// Experimental small-board calibration. Predictions are never proofs.
    Linear,
}
impl std::fmt::Display for Evaluation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Neutral => "neutral",
            Self::Tactical => "tactical",
            Self::Playout => "playout",
            Self::Linear => "linear",
        })
    }
}

pub(crate) fn estimate(
    geometry: &Geometry,
    drawn: u64,
    mode: Evaluation,
    mut visit: impl FnMut() -> Result<(), StopReason>,
) -> Result<i16, StopReason> {
    Ok(match mode {
        Evaluation::Neutral => 0,
        Evaluation::Tactical => tactical(geometry, drawn),
        Evaluation::Linear => linear::estimate(geometry, drawn),
        Evaluation::Playout => {
            let drawn = geometry.canonical(drawn).0;
            let samples = if (geometry.all & !drawn).count_ones() > 24 {
                2
            } else {
                4
            };
            let mut sum = 0;
            for sample in 0..samples {
                let mut random = Random(drawn ^ ((sample + 1) * 0x818534841524b));
                sum += i32::from(playout(geometry, drawn, &mut random, &mut visit)?);
            }
            (f64::from(sum) / samples as f64).round() as i16
        }
    })
}

struct Random(u64);
pub(crate) fn sample(
    geometry: &Geometry,
    drawn: u64,
    seed: u64,
    mut visit: impl FnMut() -> Result<(), StopReason>,
) -> Result<i16, StopReason> {
    playout(geometry, drawn, &mut Random(seed), &mut visit)
}
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
}

fn playout(
    geometry: &Geometry,
    drawn: u64,
    random: &mut Random,
    visit: &mut impl FnMut() -> Result<(), StopReason>,
) -> Result<i16, StopReason> {
    visit()?;
    if drawn == geometry.all {
        return Ok(0);
    }
    let threats = geometry.threats(drawn);
    if threats == 0 {
        if let Some(ending) = endgame::solve(geometry, drawn) {
            return Ok(ending.value);
        }
    } else if let Some(chain) = chains::find(geometry, drawn) {
        let rest = playout(geometry, drawn | chain.edges, random, visit)?;
        let take = i16::from(chain.boxes) + rest;
        return Ok(chain
            .handout
            .map(|k| take.max(i16::from(chain.boxes) - 2 * i16::from(k) - rest))
            .unwrap_or(take));
    }
    let mut available = geometry.all & !drawn;
    let mut best_rank = i32::MIN;
    let mut ties = 0;
    let mut best = 0;
    while available != 0 {
        let e = available.trailing_zeros() as u8;
        available &= available - 1;
        let captures = geometry.captures(drawn, e);
        let mut adjacent = geometry.adjacent[usize::from(e)];
        let mut safe = true;
        while adjacent != 0 {
            let b = adjacent.trailing_zeros() as usize;
            adjacent &= adjacent - 1;
            safe &= (geometry.boxes[b] & !drawn).count_ones() >= 3;
        }
        let rank = if captures > 0 {
            100 + i32::from(captures)
        } else if safe {
            10
        } else {
            0
        };
        if rank > best_rank {
            best_rank = rank;
            best = e;
            ties = 1;
        } else if rank == best_rank {
            ties += 1;
            if random.next() % ties == 0 {
                best = e;
            }
        }
    }
    if best_rank == 0 {
        // No safe move or capture: prefer a smaller immediate sacrifice. The
        // rollout's later chain policy still considers retaining control.
        let before = active(geometry, drawn);
        let mut cost = u8::MAX;
        let mut ties = 0;
        available = geometry.all & !drawn;
        while available != 0 {
            let e = available.trailing_zeros() as u8;
            available &= available - 1;
            let after = capture_closure(geometry, drawn | (1 << e));
            let loss = before - active(geometry, after);
            if loss < cost {
                cost = loss;
                best = e;
                ties = 1;
            } else if loss == cost {
                ties += 1;
                if random.next() % ties == 0 {
                    best = e;
                }
            }
        }
    }
    let captures = geometry.captures(drawn, best);
    let rest = playout(geometry, drawn | (1 << best), random, visit)?;
    Ok(if captures > 0 {
        i16::from(captures) + rest
    } else {
        -rest
    })
}

fn active(geometry: &Geometry, drawn: u64) -> u8 {
    geometry.boxes[..usize::from(geometry.size.box_count())]
        .iter()
        .filter(|&&edges| edges & !drawn != 0)
        .count() as u8
}

/// This is an evaluation of a *policy*, not a proof that greedily collecting
/// captures is optimal. Removing all pendant links exposes the remaining core
/// without depending on board orientation or the order of available captures.
fn capture_closure(geometry: &Geometry, mut drawn: u64) -> u64 {
    loop {
        let mut captures = 0;
        for &edges in &geometry.boxes[..usize::from(geometry.size.box_count())] {
            let missing = edges & !drawn;
            if missing.is_power_of_two() {
                captures |= missing;
            }
        }
        if captures == 0 {
            return drawn;
        }
        drawn |= captures;
    }
}

fn tactical(geometry: &Geometry, drawn: u64) -> i16 {
    let original = active(geometry, drawn);
    let drawn = capture_closure(geometry, drawn);
    let boxes = active(geometry, drawn);
    let captures = i16::from(original - boxes);
    if boxes == 0 {
        return captures;
    }
    // This suffix is exact only for the greedy policy that reached it. The
    // caller still marks the whole horizon evaluation as unproven.
    if let Some(ending) = endgame::solve(geometry, drawn) {
        return captures + ending.value;
    }

    captures
}
