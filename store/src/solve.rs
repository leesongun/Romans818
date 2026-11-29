use crate::{META, Result, STATES, Store, format::*};
use redb::{Durability, ReadableTable};
use shark_engine::topology::{GraphKey, census::ReducedValue};
use std::{
    ops::Bound::{Excluded, Unbounded},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct WorkLimits {
    /// Total distinct stored graphs, including previous invocations.
    pub states: u64,
    /// Pipeline graph expansion/evaluation/verification attempts this invocation.
    /// Setup and local status/probe validation are excluded.
    pub work: u64,
    /// Abstract pipeline actions attempted this invocation, across all phases.
    pub transitions: u64,
    /// Complete graph operations per durable transaction (1..=4096).
    pub batch_states: usize,
    pub time: Option<Duration>,
    pub cancel: Option<Arc<AtomicBool>>,
}
impl Default for WorkLimits {
    fn default() -> Self {
        Self {
            states: 1_000_000,
            work: 10_000,
            transitions: 500_000,
            batch_states: 64,
            time: Some(Duration::from_secs(2)),
            cancel: None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Complete,
    PhaseBoundary,
    StateBudget,
    WorkBudget,
    TransitionBudget,
    LabelingBudget,
    TimeLimit,
    Cancelled,
    ArtifactBudget,
    TaskBudget,
    IoBudget,
    ShardBudget,
}
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Complete => "complete",
            Self::PhaseBoundary => "phase_boundary",
            Self::StateBudget => "state_budget",
            Self::WorkBudget => "work_budget",
            Self::TransitionBudget => "transition_budget",
            Self::LabelingBudget => "labeling_budget",
            Self::TimeLimit => "time_limit",
            Self::Cancelled => "cancelled",
            Self::ArtifactBudget => "artifact_budget",
            Self::TaskBudget => "task_budget",
            Self::IoBudget => "io_budget",
            Self::ShardBudget => "shard_budget",
        })
    }
}
#[derive(Debug)]
pub struct Report {
    pub status: Status,
    pub stopped: Stop,
    pub work: u64,
    pub committed_work: u64,
    pub transitions: u64,
    pub commits: u64,
    pub elapsed: Duration,
}
pub(crate) struct Control<'a> {
    limits: &'a WorkLimits,
    started: Instant,
    pub work: u64,
    pub transitions: u64,
    pub stopped: Option<Stop>,
}
impl<'a> Control<'a> {
    pub fn new(limits: &'a WorkLimits) -> Self {
        Self {
            limits,
            started: Instant::now(),
            work: 0,
            transitions: 0,
            stopped: None,
        }
    }
    pub fn check(&mut self) -> bool {
        if self
            .limits
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            self.stopped = Some(Stop::Cancelled);
        } else if self
            .limits
            .time
            .is_some_and(|limit| self.started.elapsed() >= limit)
        {
            self.stopped = Some(Stop::TimeLimit);
        }
        self.stopped.is_none()
    }
    pub(crate) fn graph(&mut self) -> bool {
        if !self.check() {
            return false;
        }
        if self.work >= self.limits.work {
            self.stopped = Some(Stop::WorkBudget);
            return false;
        }
        self.work += 1;
        true
    }
    pub(crate) fn action(&mut self) -> bool {
        if !self.check() {
            return false;
        }
        if self.transitions >= self.limits.transitions {
            self.stopped = Some(Stop::TransitionBudget);
            return false;
        }
        self.transitions += 1;
        true
    }
}

fn next(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    p: &Progress,
) -> Result<Option<(DiskKey, [u8; 4])>> {
    let entry = if let Some(cursor) = &p.cursor {
        if p.phase == Phase::Census {
            table
                .range::<&[u8]>((Unbounded, Excluded(cursor.as_slice())))?
                .next_back()
        } else {
            table
                .range::<&[u8]>((Excluded(cursor.as_slice()), Unbounded))?
                .next()
        }
    } else if p.phase == Phase::Census {
        table.iter()?.next_back()
    } else {
        table.iter()?.next()
    };
    entry
        .map(|r| {
            let (k, v) = r?;
            Ok((k.value().try_into()?, v.value().try_into()?))
        })
        .transpose()
}

/// Recompute every legal action. Solving and verification use independent
/// streamed passes, and verification also checks the supplied optimal action.
pub(crate) fn evaluate(
    config: &Config,
    graph_key: GraphKey,
    mut lookup: impl FnMut(GraphKey) -> Result<Option<ReducedValue>>,
    expected: Option<ReducedValue>,
    control: &mut Control<'_>,
) -> Result<Option<ReducedValue>> {
    let graph = graph_key.graph()?;
    let mut best = ReducedValue {
        value: if graph.coins() == 0 { 0 } else { i16::MIN },
        best: None,
    };
    let mut selected = None;
    for action in graph.moves() {
        if !control.action() {
            return Ok(None);
        }
        let (child, captures) = graph.play(action)?;
        let core = config.normalization.apply(child, config.branches);
        if !core.complete {
            control.stopped = Some(Stop::LabelingBudget);
            return Ok(None);
        }
        if !control.check() {
            return Ok(None);
        }
        let value = lookup(core.key)?
            .ok_or("graph-store dependency is missing or unsolved")?
            .value;
        let score = if captures > 0 {
            i16::from(captures + core.captures) + value
        } else {
            -i16::from(core.captures) - value
        };
        if score > best.value {
            best = ReducedValue {
                value: score,
                best: Some(action),
            };
        }
        if expected.is_some_and(|e| e.best == Some(action)) {
            selected = Some(score);
        }
    }
    if expected.is_some_and(|e| {
        e.value != best.value || (e.best.is_some() && selected != Some(best.value))
    }) {
        return Err("graph-store Bellman value or recommended action is false".into());
    }
    Ok(Some(best))
}

impl Store {
    pub fn run(&self, limits: WorkLimits) -> Result<Report> {
        self.advance(limits, false)
    }
    /// Finish census without beginning evaluation; useful for external workers.
    pub fn census(&self, limits: WorkLimits) -> Result<Report> {
        self.advance(limits, true)
    }
    fn advance(&self, limits: WorkLimits, census_only: bool) -> Result<Report> {
        if !(1..=4096).contains(&limits.batch_states) {
            return Err("graph-store batch size must be 1..=4096".into());
        }
        let mut control = Control::new(&limits);
        let mut commits = 0;
        let mut committed_work = 0;
        let mut complete = false;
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
                        .ok_or("missing graph-store checkpoint")?
                        .value(),
                )?;
                let mut states = transaction.open_table(STATES)?;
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
                    let Some((disk_key, encoded)) = next(&states, &p)? else {
                        let count = match p.phase {
                            Phase::Census => p.expanded,
                            Phase::Solve => p.solved,
                            Phase::Verify => p.verified,
                            Phase::Complete => unreachable!(),
                        };
                        if count != p.states {
                            return Err("graph-store cursor skipped states".into());
                        }
                        p.phase = match p.phase {
                            Phase::Census => Phase::Solve,
                            Phase::Solve => Phase::Verify,
                            Phase::Verify => Phase::Complete,
                            Phase::Complete => unreachable!(),
                        };
                        p.cursor = None;
                        changed = true;
                        continue;
                    };
                    if !control.graph() {
                        break;
                    }
                    let graph_key = decode_key(&disk_key)?;
                    let graph = graph_key.graph()?;
                    let before = control.transitions;
                    if p.phase == Phase::Census {
                        if encoded != UNSOLVED {
                            return Err("solved record in unfinished graph census".into());
                        }
                        let mut children = Vec::with_capacity(usize::from(graph.edge_count()));
                        for action in graph.moves() {
                            if !control.action() {
                                break;
                            }
                            let (child, _) = graph.play(action)?;
                            let normalized =
                                self.config.normalization.apply(child, self.config.branches);
                            if !normalized.complete {
                                control.stopped = Some(Stop::LabelingBudget);
                                break;
                            }
                            let child_key = key(normalized.key);
                            if child_key[0] >= disk_key[0] {
                                return Err(
                                    "graph-store dependency did not decrease its layer".into()
                                );
                            }
                            children.push(child_key);
                        }
                        if !control.check() {
                            break;
                        }
                        children.sort_unstable();
                        children.dedup();
                        let mut missing = Vec::with_capacity(children.len());
                        for child in children {
                            if states.get(child.as_slice())?.is_none() {
                                missing.push(child);
                            }
                        }
                        if p.states.saturating_add(missing.len() as u64) > limits.states {
                            control.stopped = Some(Stop::StateBudget);
                            break;
                        }
                        for child in &missing {
                            states.insert(child.as_slice(), UNSOLVED.as_slice())?;
                        }
                        p.states += missing.len() as u64;
                        p.expanded += 1;
                    } else {
                        let stored = decode_value(&encoded, graph_key)?;
                        if p.phase == Phase::Verify {
                            if stored.is_none() {
                                return Err("unsolved record in graph-store verification".into());
                            }
                            let core = self.config.normalization.apply(graph, self.config.branches);
                            if !core.complete {
                                control.stopped = Some(Stop::LabelingBudget);
                                break;
                            }
                            if core.captures != 0 || core.key != graph_key {
                                return Err("graph-store key is not a canonical normal form".into());
                            }
                        } else if stored.is_some() {
                            return Err("graph-store solve cursor skipped a solved value".into());
                        }
                        let computed = evaluate(
                            &self.config,
                            graph_key,
                            |child| {
                                states
                                    .get(key(child).as_slice())?
                                    .map(|v| decode_value(v.value(), child))
                                    .transpose()
                                    .map(Option::flatten)
                            },
                            if p.phase == Phase::Verify {
                                stored
                            } else {
                                None
                            },
                            &mut control,
                        )?;
                        let Some(computed) = computed else {
                            break;
                        };
                        if !control.check() {
                            break;
                        }
                        if p.phase == Phase::Solve {
                            states
                                .insert(disk_key.as_slice(), encode_value(computed).as_slice())?;
                            p.solved += 1;
                        } else {
                            p.verified += 1;
                        }
                    }
                    p.transitions += u128::from(control.transitions - before);
                    p.cursor = Some(disk_key);
                    closed += 1;
                    changed = true;
                }
                if changed {
                    metadata.insert(1, p.encode().as_slice())?;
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
            elapsed: control.started.elapsed(),
        })
    }
}
