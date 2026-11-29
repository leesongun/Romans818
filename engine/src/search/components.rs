use super::{Abort, Bound, Bounds, Entry, Node, Searcher};
use crate::endgame::components::{Cut, State};

impl Searcher {
    pub(super) fn component_ending(
        &mut self,
        drawn: u64,
        coins: u8,
        alpha: i16,
        beta: i16,
    ) -> Result<Option<Node>, Abort> {
        let Some(state) = State::recognize(&self.geometry, drawn) else {
            return Ok(None);
        };
        let result = self.component_node(state, coins, alpha, beta)?;
        let best = if let Some(index) = result.best {
            let mut cuts = [Cut::EMPTY; 50];
            let count = state.cuts(&mut cuts);
            debug_assert!(usize::from(index) < count);
            Some(
                State::realize(&self.geometry, drawn, cuts[usize::from(index)]).ok_or_else(
                    || {
                        Abort::Data(crate::Error(
                            "component cut has no physical realization".into(),
                        ))
                    },
                )?,
            )
        } else {
            None
        };
        Ok(Some(Node {
            score: result.score,
            best,
            full: true,
        }))
    }

    fn component_node(
        &mut self,
        state: State,
        coins: u8,
        mut alpha: i16,
        mut beta: i16,
    ) -> Result<Node, Abort> {
        self.checkpoint().map_err(Abort::Limit)?;
        self.component_nodes += 1;
        if state.is_empty() {
            return Ok(Node {
                score: 0,
                best: None,
                full: true,
            });
        }
        let key = state.key();
        let mut preferred = None;
        if let Some(entry) = self.table.get(key) {
            self.table_hits += 1;
            self.component_hits += 1;
            self.dual_hits += u64::from(entry.bounds.dual());
            preferred = (entry.best != u8::MAX).then_some(entry.best);
            let bounds = entry.bounds;
            if self.material_bounds
                && bounds.kind() != Bound::Exact
                && bounds.full()
                && bounds.lower() == Some(i16::from(coins))
            {
                if let Some(best) = preferred {
                    return self.component_material_win(key, coins, best, true);
                }
            }
            match bounds.kind() {
                Bound::Exact => {
                    return Ok(Node {
                        score: bounds.score(),
                        best: preferred,
                        full: true,
                    });
                }
                Bound::Lower => alpha = alpha.max(bounds.score()),
                Bound::Upper => beta = beta.min(bounds.score()),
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
                Bound::Empty => unreachable!(),
            }
            if alpha >= beta {
                return Ok(Node {
                    score: bounds.score(),
                    best: preferred,
                    full: true,
                });
            }
        }
        let original_alpha = alpha;
        let original_beta = beta;
        let mut cuts = [Cut::EMPTY; 50];
        let count = state.cuts(&mut cuts);
        let mut order = [0u8; 50];
        for (index, at) in order[..count].iter_mut().enumerate() {
            *at = index as u8;
        }
        order[..count].sort_unstable_by_key(|&at| {
            (
                preferred != Some(at),
                std::cmp::Reverse(cuts[usize::from(at)].captures),
                at,
            )
        });
        let mut best_score = i16::MIN;
        let mut best = None;
        for &at in &order[..count] {
            let cut = cuts[usize::from(at)];
            let gain = i16::from(cut.captures);
            let rest = if gain > 0 {
                self.component_node(cut.child, coins - cut.captures, alpha - gain, beta - gain)?
            } else {
                self.component_node(cut.child, coins, -beta, -alpha)?
            };
            let score = if gain > 0 {
                gain + rest.score
            } else {
                -rest.score
            };
            if self.material_bounds && score == i16::from(coins) && score > alpha {
                return self.component_material_win(key, coins, at, false);
            }
            if score > best_score {
                best_score = score;
                best = Some(at);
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
        let merged = self
            .table
            .put(
                Entry {
                    key,
                    bounds: Bounds::new(best_score, 0, bound, true),
                    best: best.unwrap_or(u8::MAX),
                },
                self.dual_bounds,
            )
            .map_err(Abort::Data)?;
        self.bound_merges += u64::from(merged);
        Ok(Node {
            score: best_score,
            best,
            full: true,
        })
    }
    fn component_material_win(
        &mut self,
        key: u64,
        coins: u8,
        best: u8,
        cached: bool,
    ) -> Result<Node, Abort> {
        self.material_cutoffs += 1;
        self.material_cache_hits += u64::from(cached);
        let score = i16::from(coins);
        let merged = self
            .table
            .put(
                Entry {
                    key,
                    bounds: Bounds::new(score, 0, Bound::Exact, true),
                    best,
                },
                self.dual_bounds,
            )
            .map_err(Abort::Data)?;
        self.bound_merges += u64::from(merged);
        Ok(Node {
            score,
            best: Some(best),
            full: true,
        })
    }
}
