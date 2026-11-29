use super::{bundle::*, bundle_results::*, *};
use crate::{
    pack::sharded::{ShardOpenLimits, ShardedPack},
    solve::evaluate,
};
use redb::{Durability, ReadableTable};
use shark_engine::{checksum, topology::census::ReducedValue};
use std::{path::Path, time::Instant};

#[derive(Clone, Debug)]
pub struct BundleSolveOptions {
    pub work: WorkLimits,
    pub reader: ShardOpenLimits,
    /// Upper bound on completed result key/value bytes. Database pages and
    /// spare file capacity are additional, like the mutable source index.
    pub result_data_bytes: u64,
    pub reuse_snapshot: bool,
}
impl Default for BundleSolveOptions {
    fn default() -> Self {
        Self {
            work: Default::default(),
            reader: Default::default(),
            result_data_bytes: 1 << 30,
            reuse_snapshot: false,
        }
    }
}
#[derive(Clone, Debug)]
pub struct BundleSolveReport {
    pub solve_epoch: u64,
    pub layer: u8,
    pub complete: bool,
    pub stopped: Stop,
    pub jobs: u64,
    pub completed_jobs: u64,
    pub states: u64,
    pub committed_states: u64,
    pub prior_states: u64,
    pub computed: u64,
    pub attempted_work: u64,
    pub transitions: u64,
    pub commits: u64,
    pub result_data_bound: u64,
    pub file_bytes: u64,
    pub elapsed: Duration,
}
fn append_scores(
    table: &mut redb::Table<'_, &[u8], &[u8]>,
    ordinal: u64,
    mut start: u64,
    mut scores: &[u8],
) -> Result<()> {
    while !scores.is_empty() {
        let key = chunk_key(ordinal, start / CHUNK);
        let offset = (start % CHUNK) as usize;
        let value = table.get(key.as_slice())?;
        if value.as_ref().map(|v| v.value().len()).unwrap_or(0) != offset {
            return Err("result chunk disagrees with its durable position".into());
        }
        let mut bytes = value
            .as_ref()
            .map(|v| v.value().to_vec())
            .unwrap_or_default();
        drop(value);
        let n = scores.len().min(CHUNK as usize - offset);
        bytes.extend(&scores[..n]);
        table.insert(key.as_slice(), bytes.as_slice())?;
        start += n as u64;
        scores = &scores[n..];
    }
    Ok(())
}
pub fn solve_bundle(
    input: impl AsRef<Path>,
    lower: Option<&Path>,
    output: impl AsRef<Path>,
    options: BundleSolveOptions,
) -> Result<BundleSolveReport> {
    if !(1..=4096).contains(&options.work.batch_states) {
        return Err("worker batch must be 1..4096".into());
    }
    let started = Instant::now();
    let mut control = Control::new(&options.work);
    checked(&mut control)?;
    let input = input.as_ref();
    let output = output.as_ref();
    if output.canonicalize().ok() == Some(input.canonicalize()?) {
        return Err("result container must differ from its input".into());
    }
    let mut bundle = Bundle::open(input, options.reader.canonical_branches)?;
    let h = bundle.header.clone();
    if h.states > options.work.states {
        return Err("packed worker volume exceeds its state cap".into());
    }
    let chunks = u128::from(h.states).div_ceil(u128::from(CHUNK)) + u128::from(h.jobs) - 1;
    let bound = u128::from(h.states) + u128::from(h.jobs) * 352 + chunks * 16 + 314;
    if bound > u128::from(options.result_data_bytes) {
        return Err("result container exceeds its key/value data cap".into());
    }
    bundle.verify_index(&mut control)?;
    let source = if let Some(path) = lower {
        let p = ShardedPack::open(path, options.reader)?;
        p.worker_source(
            &h.template.config.graph,
            h.template.layer,
            options.reuse_snapshot,
        )?;
        let target = output_target(output)?;
        if target == path.canonicalize()? || p.is_generation_path(&target)? {
            return Err("result output overlaps immutable inputs".into());
        }
        Some(p)
    } else {
        if h.template.layer != 0 {
            return Err("nonterminal packed jobs require --graph-shards".into());
        }
        None
    };
    let results = Results::open(output, &h, options.reader.cache_bytes, true)?;
    let initial = results.progress(&h)?;
    let mut prior = initial.completed_states;
    if initial.next < h.jobs {
        prior += results.state(&bundle.job(initial.next)?.header)?.position;
    }
    let (mut commits, mut computed) = (0, 0);
    while control.check() {
        let p = results.progress(&h)?;
        if p.next == h.jobs {
            break;
        }
        let mut job = bundle.job(p.next)?;
        let header = job.header.clone();
        let state = results.state(&header)?;
        if state.position != 0 {
            job.seek(state.position - 1)?;
            let rank = job.rank()?;
            if state.previous != Some(header.row(&rank, None)?.cursor()) {
                return Err("result resume cursor disagrees with its input".into());
            }
        }
        while control.check() {
            let mut tx = results.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            let mut closed = 0;
            let task_done;
            {
                let mut meta = tx.open_table(RESULT_META)?;
                let mut p = WorkerProgress::decode(
                    meta.get(1)?.ok_or("missing worker progress")?.value(),
                    &h,
                )?;
                if p.next != header.ordinal - h.first {
                    return Err("result task cursor changed".into());
                }
                let mut tasks = tx.open_table(TASKS)?;
                let mut state = tasks
                    .get(header.ordinal)?
                    .map(|v| TaskState::decode(v.value(), &header))
                    .transpose()?
                    .unwrap_or_else(|| TaskState::new(&header));
                if state.position == header.states {
                    return Err("completed task after worker cursor".into());
                }
                job.seek(state.position)?;
                let first = state.position;
                let mut scores = Vec::with_capacity(options.work.batch_states);
                while closed < options.work.batch_states && state.position < header.states {
                    if !control.graph() {
                        break;
                    }
                    let rank = job.rank()?;
                    let row = header.row(&rank, None)?;
                    if state
                        .previous
                        .is_some_and(|previous| previous >= row.cursor())
                    {
                        return Err("packed rows are duplicated or out of source order".into());
                    }
                    crate::pack::normal_form(&header.config.graph, row.canonical.key)?;
                    let before = control.transitions;
                    let value = evaluate(
                        &header.config.graph,
                        row.canonical.key,
                        |child| {
                            if child.graph()?.edge_count() >= header.layer {
                                return Err("worker dependency does not descend".into());
                            }
                            Ok(source
                                .as_ref()
                                .map(|s| s.worker_value(child))
                                .transpose()?
                                .flatten()
                                .map(|v| ReducedValue {
                                    value: i16::from(v),
                                    best: None,
                                }))
                        },
                        None,
                        &mut control,
                    )?;
                    let Some(value) = value else {
                        break;
                    };
                    if !control.check() {
                        break;
                    }
                    let value = value.value;
                    if value.abs() > i16::from(row.canonical.coins)
                        || (value - i16::from(row.canonical.coins)) % 2 != 0
                    {
                        return Err("invalid packed worker score".into());
                    }
                    let byte = value as i8 as u8;
                    scores.push(byte);
                    state.position += 1;
                    state.previous = Some(row.cursor());
                    state.job_crc = checksum::update(state.job_crc, &rank);
                    state.result_crc = checksum::update(state.result_crc, &[byte]);
                    state.transitions = state
                        .transitions
                        .checked_add(control.transitions - before)
                        .ok_or("worker task cut overflow")?;
                    p.transitions = p
                        .transitions
                        .checked_add(u128::from(control.transitions - before))
                        .ok_or("worker cut overflow")?;
                    closed += 1;
                }
                task_done = state.position == header.states;
                if closed != 0 {
                    if task_done {
                        if state.job_crc != header.payload_crc {
                            return Err("packed input checksum changed or is false".into());
                        }
                        p.next += 1;
                        p.completed_states = p
                            .completed_states
                            .checked_add(header.states)
                            .ok_or("worker state overflow")?;
                    }
                    WorkerProgress::decode(&p.encode(), &h)?;
                    let mut chunks = tx.open_table(SCORES)?;
                    append_scores(&mut chunks, header.ordinal, first, &scores)?;
                    tasks.insert(header.ordinal, state.encode(&header).as_slice())?;
                    meta.insert(1, p.encode().as_slice())?;
                }
            }
            if closed != 0 {
                tx.commit()?;
                commits += 1;
                computed += closed as u64;
            } else {
                tx.abort()?;
            }
            if task_done || closed == 0 {
                break;
            }
        }
    }
    let p = results.progress(&h)?;
    let mut committed = p.completed_states;
    if p.next < h.jobs {
        committed += results.state(&bundle.job(p.next)?.header)?.position;
    }
    let complete = p.next == h.jobs;
    Ok(BundleSolveReport {
        solve_epoch: h.template.epoch,
        layer: h.template.layer,
        complete,
        stopped: if complete {
            Stop::Complete
        } else {
            control.stopped.unwrap_or(Stop::WorkBudget)
        },
        jobs: h.jobs,
        completed_jobs: p.next,
        states: h.states,
        committed_states: committed,
        prior_states: prior,
        computed,
        attempted_work: control.work,
        transitions: control.transitions,
        commits,
        result_data_bound: bound as u64,
        file_bytes: results.path.metadata()?.len(),
        elapsed: started.elapsed(),
    })
}
