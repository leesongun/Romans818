//! Compact cache provenance. Only full-game bounds are joined;
//! heuristic horizons keep the previous single-report replacement behavior.

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    Empty,
    Exact,
    Lower,
    Upper,
    Interval,
}

const FULL: u8 = 8;
const DUAL: u8 = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Flags pack proof provenance and bound kind. A full-game upper endpoint fits
// in i8 on the supported boards (at most 25 boxes). Six bytes keep the enclosing
// geometric and topology rows at their previous 16/56-byte capacities.
pub(super) struct Bounds {
    score: i16,
    depth: u16,
    upper: i8,
    flags: u8,
}
pub(super) struct Joined {
    pub bounds: Bounds,
    pub use_old_best: bool,
    pub merged: bool,
}
#[derive(Debug)]
pub(super) struct Conflict;

impl Bounds {
    pub const EMPTY: Self = Self {
        score: 0,
        depth: 0,
        upper: 0,
        flags: 0,
    };
    pub fn new(score: i16, depth: u16, kind: Bound, full: bool) -> Self {
        debug_assert!(matches!(kind, Bound::Exact | Bound::Lower | Bound::Upper));
        Self {
            score,
            depth,
            upper: 0,
            flags: kind as u8 | if full { FULL } else { 0 },
        }
    }
    pub fn kind(self) -> Bound {
        match self.flags & 7 {
            0 => Bound::Empty,
            1 => Bound::Exact,
            2 => Bound::Lower,
            3 => Bound::Upper,
            4 => Bound::Interval,
            _ => unreachable!("cache bound tag"),
        }
    }
    pub fn full(self) -> bool {
        self.flags & FULL != 0
    }
    pub fn dual(self) -> bool {
        self.flags & DUAL != 0
    }
    pub fn empty(self) -> bool {
        self.kind() == Bound::Empty
    }
    pub fn score(self) -> i16 {
        self.score
    }
    pub fn depth(self) -> u16 {
        self.depth
    }
    pub fn lower(self) -> Option<i16> {
        matches!(self.kind(), Bound::Exact | Bound::Lower | Bound::Interval).then_some(self.score)
    }
    pub fn upper(self) -> Option<i16> {
        match self.kind() {
            Bound::Exact | Bound::Upper => Some(self.score),
            Bound::Interval => Some(i16::from(self.upper)),
            _ => None,
        }
    }

    /// The lower-bound contributor owns the witness move. An upper-bound
    /// search's hint may fail to attain the value when the bounds meet.
    /// Conflicting proved reports are rejected before replacing the old row.
    pub fn join(self, incoming: Self) -> Result<Joined, Conflict> {
        if !self.full() || !incoming.full() {
            return Ok(Joined {
                bounds: incoming,
                use_old_best: false,
                merged: false,
            });
        }
        let lower = match (self.lower(), incoming.lower()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let upper = match (self.upper(), incoming.upper()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if matches!((lower,upper),(Some(a),Some(b)) if a>b) {
            return Err(Conflict);
        }
        if self.kind() == Bound::Exact {
            return Ok(Joined {
                bounds: self,
                use_old_best: true,
                merged: false,
            });
        }
        if incoming.kind() == Bound::Exact {
            return Ok(Joined {
                bounds: incoming,
                use_old_best: false,
                merged: false,
            });
        }
        let use_old_best = if let Some(old) = self.lower() {
            incoming.lower().is_none_or(|new| old >= new)
        } else if incoming.lower().is_some() {
            false
        } else {
            self.upper() <= incoming.upper()
        };
        let depth = self.depth.max(incoming.depth);
        let (bounds, merged) = match (lower, upper) {
            (Some(lo), Some(hi)) => {
                let upper = i8::try_from(hi).map_err(|_| Conflict)?;
                let kind = if lo == hi {
                    Bound::Exact
                } else {
                    Bound::Interval
                };
                let improved = self.lower() != Some(lo) || self.upper() != Some(hi);
                (
                    Self {
                        score: lo,
                        depth,
                        upper,
                        flags: kind as u8 | FULL | DUAL,
                    },
                    improved,
                )
            }
            (Some(lo), None) => (Self::new(lo, depth, Bound::Lower, true), false),
            (None, Some(hi)) => (Self::new(hi, depth, Bound::Upper, true), false),
            (None, None) => unreachable!("empty proved cache report"),
        };
        Ok(Joined {
            bounds,
            use_old_best,
            merged,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_valid_full_intersections_keep_the_lower_witness_and_proof_status() {
        for value in -25..=25 {
            for lower in -25..=value {
                for upper in value..=25 {
                    let lo = Bounds::new(lower, 17, Bound::Lower, true);
                    let hi = Bounds::new(upper, 21, Bound::Upper, true);
                    for (old, new, old_witness) in [(lo, hi, true), (hi, lo, false)] {
                        let joined = old.join(new).unwrap();
                        assert_eq!(joined.bounds.lower(), Some(lower));
                        assert_eq!(joined.bounds.upper(), Some(upper));
                        assert!(joined.bounds.full() && joined.bounds.dual() && joined.merged);
                        assert_eq!(joined.use_old_best, old_witness);
                        assert_eq!(joined.bounds.kind() == Bound::Exact, lower == upper);
                        if lower == upper {
                            assert_eq!(joined.bounds.score(), value);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn approximate_coincidence_and_mixed_provenance_never_create_a_dual_proof() {
        for full_old in [false, true] {
            for full_new in [false, true] {
                if full_old && full_new {
                    continue;
                }
                for old_depth in [0, 64, 512] {
                    for new_depth in [0, 64, 512] {
                        let old = Bounds::new(3, old_depth, Bound::Lower, full_old);
                        let new = Bounds::new(3, new_depth, Bound::Upper, full_new);
                        let joined = old.join(new).unwrap();
                        assert_eq!(joined.bounds, new);
                        assert!(!joined.bounds.dual() && !joined.merged);
                        assert_eq!(joined.bounds.kind(), Bound::Upper);
                        assert!(!joined.use_old_best);
                    }
                }
            }
        }
    }

    #[test]
    fn tightening_never_replaces_a_lower_witness_with_an_upper_hint() {
        let lower = Bounds::new(-3, 12, Bound::Lower, true);
        let upper = Bounds::new(7, 9, Bound::Upper, true);
        let range = lower.join(upper).unwrap().bounds;
        let tighter = range.join(Bounds::new(-3, 15, Bound::Upper, true)).unwrap();
        assert!(tighter.use_old_best && tighter.merged);
        assert_eq!(tighter.bounds.kind(), Bound::Exact);
        assert_eq!(tighter.bounds.score(), -3);
        assert!(
            tighter
                .bounds
                .join(Bounds::new(-4, 0, Bound::Lower, true))
                .unwrap()
                .use_old_best
        );
        let raised = range.join(Bounds::new(2, 0, Bound::Lower, true)).unwrap();
        assert!(!raised.use_old_best && raised.merged);
        assert_eq!(raised.bounds.lower(), Some(2));
        assert!(range.join(Bounds::new(8, 0, Bound::Lower, true)).is_err());
        assert!(range.join(Bounds::new(-4, 0, Bound::Upper, true)).is_err());
    }
}
