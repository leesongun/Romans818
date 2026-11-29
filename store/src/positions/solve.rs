use super::{index, *};
use crate::{
    Report, Stop, WorkLimits,
    solve::{Control, evaluate},
};
use redb::Durability;
use shark_engine::topology::{census::ReducedValue, physical_actions};
use std::time::Instant;

impl PositionStore {
    pub fn run(&self, limits: WorkLimits) -> Result<Report> {
        self.advance(limits, false)
    }
    /// Finish census without beginning evaluation; useful for external workers.
    pub fn census(&self, limits: WorkLimits) -> Result<Report> {
        self.advance(limits, true)
    }
    fn advance(&self, limits: WorkLimits, census_only: bool) -> Result<Report> {
        if !(1..=4096).contains(&limits.batch_states) {
            return Err("position-store batch size must be 1..=4096".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&limits);
        let mut commits = 0;
        let mut committed_work = 0;
        let mut complete = false;
        let c = &self.config;
        while control.check() && !complete {
            let mut transaction = self.db.begin_write()?;
            transaction.set_durability(Durability::Immediate);
            let mut changed = false;
            let mut closed = 0;
            {
                let mut metadata = transaction.open_table(META)?;
                let mut p = Progress::decode(
                    metadata
                        .get(1)?
                        .ok_or("missing position-store checkpoint")?
                        .value(),
                )?;
                let mut epoch = Epoch::read(&metadata)?;
                epoch.validate(c, &p)?;
                let mut states = transaction.open_multimap_table(STATES)?;
                if p.states > limits.states && p.phase != Phase::Complete {
                    control.stopped = Some(Stop::StateBudget);
                }
                while closed < limits.batch_states && control.stopped.is_none() {
                    if p.phase == Phase::Complete {
                        complete = true;
                        break;
                    }
                    if census_only && p.phase != Phase::Census {
                        control.stopped = Some(Stop::PhaseBoundary);
                        break;
                    }
                    let Some(row) = index::next(&states, c, &p)? else {
                        let count = match p.phase {
                            Phase::Census => p.expanded,
                            Phase::Solve => p.solved,
                            Phase::Verify => p.verified,
                            Phase::Complete => unreachable!(),
                        };
                        if count != p.states {
                            return Err("position-store cursor skipped states".into());
                        }
                        let previous = p.phase;
                        p.phase = match p.phase {
                            Phase::Census => Phase::Solve,
                            Phase::Solve => Phase::Verify,
                            Phase::Verify => Phase::Complete,
                            Phase::Complete => unreachable!(),
                        };
                        p.cursor = None;
                        if previous == Phase::Solve {
                            epoch.begin_verify(&mut p);
                        }
                        changed = true;
                        continue;
                    };
                    if !control.graph() {
                        break;
                    }
                    let graph_key = row.canonical.key;
                    let before = control.transitions;
                    if p.phase == Phase::Census {
                        if row.value.is_some() {
                            return Err("solved record in unfinished position census".into());
                        }
                        let mut children = Vec::with_capacity(usize::from(row.bucket[0]));
                        for (_, edge) in physical_actions(c.size, row.drawn, &row.canonical)? {
                            if !control.action() {
                                break;
                            }
                            let drawn = row.drawn | (1 << edge.index(c.size)?);
                            let (core, drawn) = c.graph.normalization.apply_drawn(
                                c.size,
                                drawn,
                                c.graph.branches,
                            )?;
                            if !core.complete {
                                control.stopped = Some(Stop::LabelingBudget);
                                break;
                            }
                            // Labeling work can depend on the source permutation.
                            // The saved physical representative must also fit the
                            // allowance used to reconstruct it on subsequent runs.
                            let physical =
                                Graph::from_drawn(c.size, drawn)?.canonicalize(c.graph.branches);
                            if !physical.complete {
                                control.stopped = Some(Stop::LabelingBudget);
                                break;
                            }
                            if physical.key != core.key || c.bucket(core.key)[0] >= row.bucket[0] {
                                return Err(
                                    "position-store physical dependency is inconsistent".into()
                                );
                            }
                            children.push((core.key, drawn));
                        }
                        if !control.check() {
                            break;
                        }
                        children.sort_unstable_by_key(|entry| entry.0);
                        children.dedup_by_key(|entry| entry.0);
                        let mut missing = Vec::with_capacity(children.len());
                        for (key, drawn) in children {
                            if index::lookup(&states, c, key)?.is_none() {
                                missing.push((key, drawn));
                            }
                            if !control.check() {
                                break;
                            }
                        }
                        if !control.check() {
                            break;
                        }
                        if p.states.saturating_add(missing.len() as u64) > limits.states {
                            control.stopped = Some(Stop::StateBudget);
                            break;
                        }
                        for (key, drawn) in &missing {
                            if states.insert(
                                c.bucket(*key).as_slice(),
                                c.encode_row(*drawn, None)?.as_slice(),
                            )? {
                                return Err(
                                    "position-store duplicate physical representative".into()
                                );
                            }
                        }
                        p.states += missing.len() as u64;
                        p.expanded += 1;
                    } else {
                        if p.phase == Phase::Verify {
                            if row.value.is_none() {
                                return Err("unsolved record in position verification".into());
                            }
                            let core = c
                                .graph
                                .normalization
                                .apply(graph_key.graph()?, c.graph.branches);
                            if !core.complete {
                                control.stopped = Some(Stop::LabelingBudget);
                                break;
                            }
                            if core.key != graph_key || core.captures != 0 {
                                return Err(
                                    "position-store representative is not a normal form".into()
                                );
                            }
                            index::lookup(&states, c, graph_key)?
                                .ok_or("missing position-store identity")?;
                        } else if row.value.is_some() && !epoch.active {
                            return Err("position-store solve cursor skipped a solved value".into());
                        }
                        let computed = evaluate(
                            &c.graph,
                            graph_key,
                            |child| {
                                let found = index::lookup(&states, c, child)?;
                                if epoch.active
                                    && found.as_ref().is_some_and(|r| {
                                        p.cursor.is_none_or(|cur| r.cursor() > cur)
                                    })
                                {
                                    return Err(
                                        "dependency has not been recomputed in this solve epoch"
                                            .into(),
                                    );
                                }
                                Ok(found
                                    .and_then(|r| r.value)
                                    .map(|value| ReducedValue { value, best: None }))
                            },
                            if p.phase == Phase::Verify {
                                row.value.map(|value| ReducedValue { value, best: None })
                            } else {
                                None
                            },
                            &mut control,
                        )?;
                        let Some(computed) = computed else { break };
                        if !control.check() {
                            break;
                        }
                        if p.phase == Phase::Solve {
                            if !states.remove(row.bucket.as_slice(), row.encoded.as_slice())? {
                                return Err("position-store solve row disappeared".into());
                            }
                            states.insert(
                                row.bucket.as_slice(),
                                c.encode_row(row.drawn, Some(computed.value))?.as_slice(),
                            )?;
                            p.solved += 1;
                        } else {
                            p.verified += 1;
                        }
                    }
                    p.transitions += u128::from(control.transitions - before);
                    p.cursor = Some(row.cursor());
                    closed += 1;
                    changed = true;
                }
                if changed {
                    metadata.insert(1, p.encode().as_slice())?;
                    epoch.store(&mut metadata)?;
                }
            }
            if changed {
                transaction.commit()?;
                commits += 1;
                committed_work += closed as u64;
            } else {
                transaction.abort()?;
            }
        }
        let status = self.status()?;
        let stopped = if status.phase == Phase::Complete {
            Stop::Complete
        } else {
            control.stopped.unwrap_or(Stop::WorkBudget)
        };
        Ok(Report {
            status,
            stopped,
            work: control.work,
            committed_work,
            transitions: control.transitions,
            commits,
            elapsed: started.elapsed(),
        })
    }
}
