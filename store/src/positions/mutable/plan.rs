use super::journal::Changes;
use super::*;
use shark_engine::topology::{capture::Normalized, physical_actions};
use std::sync::atomic::Ordering;

pub(super) struct Known {
    pub value: Option<i16>,
    pub cursor: crate::format::DiskKey,
}
struct Cut {
    key: GraphKey,
    gain: i16,
    retains: bool,
}
struct Parent {
    row: Row,
    cuts: Vec<Cut>,
    transitions: u64,
}
fn cut(captures: u8, core: Normalized) -> Cut {
    Cut {
        key: core.key,
        gain: if captures > 0 {
            i16::from(captures + core.captures)
        } else {
            -i16::from(core.captures)
        },
        retains: captures > 0,
    }
}
fn live(control: &mut Control<'_>, limits: &WorkLimits, started: Instant) -> bool {
    if limits
        .cancel
        .as_ref()
        .is_some_and(|v| v.load(Ordering::Relaxed))
    {
        control.stopped = Some(Stop::Cancelled);
    } else if limits.time.is_some_and(|v| started.elapsed() >= v) {
        control.stopped = Some(Stop::TimeLimit);
    }
    !matches!(control.stopped, Some(Stop::Cancelled | Stop::TimeLimit))
}
impl ShardedPositionStore {
    pub(super) fn plan(
        &self,
        before: &Progress,
        epoch: &Epoch,
        first: Row,
        limits: &MutableLimits,
        control: &mut Control<'_>,
        started: Instant,
    ) -> Result<(Progress, Changes, usize)> {
        let part = self.layout.part(first.bucket);
        let mut scan = before.clone();
        let mut next = Some(first);
        let mut parents = Vec::new();
        let mut requests = BTreeMap::<GraphKey, u64>::new();
        while parents.len() < limits.work.batch_states {
            if !parents.is_empty() && requests.len() + 61 > 65_536 {
                break;
            }
            let Some(row) = next.take() else { break };
            if self.layout.part(row.bucket) != part {
                break;
            }
            if !control.graph() {
                break;
            }
            if before.phase == Phase::Census && row.value.is_some() {
                return Err("solved row in mutable census".into());
            }
            if before.phase == Phase::Solve && row.value.is_some() && !epoch.active {
                return Err("mutable solve cursor skipped solved data".into());
            }
            if before.phase == Phase::Verify {
                if row.value.is_none() {
                    return Err("unsolved mutable row in verification".into());
                }
                let core = self
                    .config
                    .graph
                    .normalization
                    .apply(row.canonical.key.graph()?, self.config.graph.branches);
                if !core.complete {
                    control.stopped = Some(Stop::LabelingBudget);
                    break;
                }
                if core.key != row.canonical.key || core.captures != 0 {
                    return Err("mutable representative is not a normal form".into());
                }
            }
            let mut cuts = Vec::new();
            let mut children = BTreeMap::new();
            let start = control.transitions;
            let graph = row.canonical.key.graph()?;
            if before.phase == Phase::Census {
                for (action, edge) in physical_actions(self.config.size, row.drawn, &row.canonical)?
                {
                    if !control.action() {
                        break;
                    }
                    let (_, captures) = graph.play(action)?;
                    let (core, drawn) = self.config.graph.normalization.apply_drawn(
                        self.config.size,
                        row.drawn | (1 << edge.index(self.config.size)?),
                        self.config.graph.branches,
                    )?;
                    if !core.complete {
                        control.stopped = Some(Stop::LabelingBudget);
                        break;
                    }
                    let physical = Graph::from_drawn(self.config.size, drawn)?
                        .canonicalize(self.config.graph.branches);
                    if !physical.complete {
                        control.stopped = Some(Stop::LabelingBudget);
                        break;
                    }
                    if physical.key != core.key || self.config.bucket(core.key)[0] >= row.bucket[0]
                    {
                        return Err("mutable physical dependency is inconsistent".into());
                    }
                    children.insert(core.key, drawn);
                    cuts.push(cut(captures, core));
                }
            } else {
                for action in graph.moves() {
                    if !control.action() {
                        break;
                    }
                    let (child, captures) = graph.play(action)?;
                    let core = self
                        .config
                        .graph
                        .normalization
                        .apply(child, self.config.graph.branches);
                    if !core.complete {
                        control.stopped = Some(Stop::LabelingBudget);
                        break;
                    }
                    if self.config.bucket(core.key)[0] >= row.bucket[0] {
                        return Err("mutable dependency does not descend".into());
                    }
                    children.insert(core.key, 0);
                    cuts.push(cut(captures, core));
                }
            }
            if control.stopped.is_some() {
                break;
            }
            requests.extend(children);
            if before.phase == Phase::Verify {
                requests.insert(row.canonical.key, row.drawn);
            }
            scan.cursor = Some(row.cursor());
            let transitions = control.transitions - start;
            parents.push(Parent {
                row,
                cuts,
                transitions,
            });
            next = self.next(&scan)?;
        }
        let mut after = before.clone();
        let mut changes = Changes::new();
        if parents.is_empty() || !live(control, &limits.work, started) {
            return Ok((after, changes, 0));
        }
        let Some(known) = self.lookup_many(&requests, || live(control, &limits.work, started))?
        else {
            return Ok((after, changes, 0));
        };
        let mut discovered = BTreeMap::<GraphKey, u64>::new();
        let mut bytes = 250u64;
        let mut staged = 0;
        for parent in parents {
            if !live(control, &limits.work, started) {
                break;
            }
            if before.phase == Phase::Census {
                let mut children = BTreeMap::new();
                for c in &parent.cuts {
                    children.insert(c.key, requests[&c.key]);
                }
                let mut additions = Vec::new();
                let mut counts = BTreeMap::<Part, u64>::new();
                for (key, drawn) in children {
                    if !discovered.contains_key(&key) && known[&key].is_none() {
                        let bucket = self.config.bucket(key);
                        let id = self.layout.part(bucket);
                        let previous = self.part_stats(id)?.unwrap_or_default().rows;
                        let proposed = counts.entry(id).or_default();
                        *proposed += 1;
                        if previous + changes.get(&id).map_or(0, |m| m.len() as u64) + *proposed
                            > limits.shard_rows
                        {
                            control.stopped = Some(Stop::ShardBudget);
                            break;
                        }
                        let rank = shark_engine::tablebase::index::rank(
                            self.config.size.edge_mask() ^ drawn,
                            self.config.size.edge_count(),
                        )?;
                        additions.push((
                            key,
                            drawn,
                            id,
                            Change {
                                key: self.layout.key(bucket, rank),
                                before: None,
                                after: UNSOLVED,
                            },
                        ));
                    }
                }
                if matches!(control.stopped, Some(Stop::ShardBudget)) {
                    break;
                }
                if after
                    .states
                    .checked_add(additions.len() as u64)
                    .is_none_or(|n| n > limits.work.states)
                {
                    control.stopped = Some(Stop::StateBudget);
                    break;
                }
                let extra = additions
                    .iter()
                    .map(|(_, _, _, c)| 14 + c.key.len() as u64)
                    .sum::<u64>()
                    + counts.keys().filter(|p| !changes.contains_key(*p)).count() as u64 * 79;
                if bytes + extra > limits.journal_bytes {
                    control.stopped = Some(Stop::IoBudget);
                    break;
                }
                bytes += extra;
                for (key, drawn, id, c) in additions {
                    discovered.insert(key, drawn);
                    changes.entry(id).or_default().insert(c.key.clone(), c);
                    after.states += 1;
                }
                after.expanded += 1;
            } else {
                let mut value = if parent.row.canonical.coins == 0 {
                    0
                } else {
                    i16::MIN
                };
                for c in &parent.cuts {
                    let found = known[&c.key]
                        .as_ref()
                        .ok_or("mutable dependency is missing")?;
                    if epoch.active && before.cursor.is_none_or(|cursor| found.cursor > cursor) {
                        return Err(
                            "mutable dependency has not been recomputed in this epoch".into()
                        );
                    }
                    let child = found.value.ok_or("mutable dependency is unsolved")?;
                    value = value.max(c.gain + if c.retains { child } else { -child });
                }
                if before.phase == Phase::Verify {
                    if known[&parent.row.canonical.key].is_none() || parent.row.value != Some(value)
                    {
                        return Err("mutable Bellman value is false".into());
                    }
                    after.verified += 1;
                } else {
                    let c = Change {
                        key: self.layout.key(parent.row.bucket, parent.row.rank),
                        before: Some(*parent.row.encoded.last().unwrap()),
                        after: value as i8 as u8,
                    };
                    let extra =
                        14 + c.key.len() as u64 + if changes.contains_key(&part) { 0 } else { 79 };
                    if bytes + extra > limits.journal_bytes {
                        control.stopped = Some(Stop::IoBudget);
                        break;
                    }
                    bytes += extra;
                    changes.entry(part).or_default().insert(c.key.clone(), c);
                    after.solved += 1;
                }
            }
            after.transitions = after
                .transitions
                .checked_add(u128::from(parent.transitions))
                .ok_or("mutable transition count overflow")?;
            after.cursor = Some(parent.row.cursor());
            staged += 1;
        }
        Ok((after, changes, staged))
    }
    pub(super) fn lookup_many(
        &self,
        keys: &BTreeMap<GraphKey, u64>,
        mut check: impl FnMut() -> bool,
    ) -> Result<Option<BTreeMap<GraphKey, Option<Known>>>> {
        let mut groups = BTreeMap::<Part, Vec<GraphKey>>::new();
        for &key in keys.keys() {
            groups
                .entry(self.layout.part(self.config.bucket(key)))
                .or_default()
                .push(key);
        }
        let mut out = BTreeMap::new();
        for (part, keys) in groups {
            if !check() {
                return Ok(None);
            }
            let Some(stats) = self.part_stats(part)? else {
                for key in keys {
                    out.insert(key, None);
                }
                continue;
            };
            let values = self.with_part(part, false, |db| {
                if Self::shard_stats(db)? != stats {
                    return Err(
                        "mutable shard revision disagrees with its committed catalog".into(),
                    );
                }
                let tx = db.begin_read()?;
                let table = tx.open_table(ROWS)?;
                let mut values = Vec::new();
                for key in keys {
                    if !check() {
                        return Ok(None);
                    }
                    let bucket = self.config.bucket(key);
                    let low = self.layout.key(bucket, 0);
                    let high = self.layout.key(bucket, self.layout.rank_mask(bucket[0]));
                    let mut found = None;
                    for item in table.range(low.as_slice()..=high.as_slice())? {
                        let (k, v) = item?;
                        let row = self.layout.row(&self.config, part, k.value(), v.value())?;
                        if row.canonical.key == key {
                            if found.is_some() {
                                return Err("duplicate mutable graph identity".into());
                            }
                            found = Some(Known {
                                value: row.value,
                                cursor: row.cursor(),
                            });
                        }
                    }
                    values.push((key, found));
                }
                Ok(Some(values))
            })?;
            let Some(values) = values else {
                return Ok(None);
            };
            out.extend(values);
        }
        Ok(Some(out))
    }
}
