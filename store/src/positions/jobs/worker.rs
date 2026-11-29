use super::{codec::*, *};
use crate::{
    pack::{Temporary, parent, sharded::ShardedPack},
    solve::evaluate,
};
use shark_engine::{checksum, topology::census::ReducedValue};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

/// Compute a complete bounded job from shared immutable lower-layer inputs.
/// No mutable database is opened. Failed work preserves an existing result.
pub fn solve_job(
    job: impl AsRef<Path>,
    inputs: Option<&Path>,
    output: impl AsRef<Path>,
    options: JobSolveOptions,
) -> Result<JobSolveReport> {
    let started = Instant::now();
    let mut control = Control::new(&options.work);
    checked(&mut control)?;
    let job = job.as_ref();
    let output = output.as_ref();
    if output.canonicalize().ok() == Some(job.canonicalize()?) {
        return Err("worker output must differ from its job input".into());
    }
    let mut job = Input::open(job, Kind::Job, options.reader.canonical_branches)?;
    let h = &job.header;
    if h.states > options.work.states || h.states > options.work.work {
        return Err("worker job exceeds its state/work cap".into());
    }
    let source = if let Some(path) = inputs {
        let source = ShardedPack::open(path, options.reader)?;
        source.worker_source(&h.config.graph, h.layer, options.reuse_snapshot)?;
        let target = output_target(output)?;
        if target == path.canonicalize()? || source.is_generation_path(&target)? {
            return Err("worker output must differ from its immutable inputs".into());
        }
        Some(source)
    } else {
        if h.layer != 0 {
            return Err("nonterminal worker jobs require lower-layer --graph-shards inputs".into());
        }
        None
    };
    let mut result = h.clone();
    result.kind = Kind::Result;
    result.job_header_crc = h.crc();
    result.job_payload_crc = h.payload_crc;
    let layer = h.layer;
    if result.file_bytes()? > options.artifact_bytes {
        return Err("worker result exceeds its artifact budget".into());
    }
    job.verify(&mut control)?;
    let temporary = Temporary::new(parent(output))?;
    let pending = temporary.0.join("result");
    let mut file = BufWriter::new(new_file(&pending)?);
    file.write_all(&[0; HEADER])?;
    let mut crc = result.seed();
    let mut job_crc = job.header.seed();
    let mut previous = None;
    for _ in 0..job.header.states {
        if !control.graph() {
            checked(&mut control)?;
        }
        let rank = job.rank()?;
        job_crc = checksum::update(job_crc, &rank);
        let row = job.header.row(&rank, None)?;
        if previous.is_some_and(|p| p >= row.cursor()) {
            return Err("worker job rows are duplicated or out of source order".into());
        }
        previous = Some(row.cursor());
        crate::pack::normal_form(&job.header.config.graph, row.canonical.key)?;
        let value = evaluate(
            &job.header.config.graph,
            row.canonical.key,
            |child| {
                if child.graph()?.edge_count() >= layer {
                    return Err("worker dependency does not descend below its job layer".into());
                }
                source
                    .as_ref()
                    .map(|s| s.worker_value(child))
                    .transpose()
                    .map(|v| {
                        v.flatten().map(|value| ReducedValue {
                            value: i16::from(value),
                            best: None,
                        })
                    })
            },
            None,
            &mut control,
        )?
        .ok_or_else(|| format!("worker evaluation stopped: {}", control.stopped.unwrap()))?
        .value;
        if value.abs() > i16::from(row.canonical.coins)
            || (value - i16::from(row.canonical.coins)) % 2 != 0
        {
            return Err("worker recurrence produced an invalid score".into());
        }
        let byte = [value as i8 as u8];
        file.write_all(&byte)?;
        crc = checksum::update(crc, &byte);
    }
    if job_crc != job.header.payload_crc {
        return Err("worker job changed during evaluation".into());
    }
    checked(&mut control)?;
    result.payload_crc = crc;
    result.transitions = control.transitions;
    file.flush()?;
    finish(file.get_mut(), &result)?;
    drop(file);
    let mut test = Input::open(&pending, Kind::Result, options.reader.canonical_branches)?;
    if !test.header.matches_job(&job.header) {
        return Err("worker result lost its job binding".into());
    }
    test.verify(&mut control)?;
    drop(test);
    checked(&mut control)?;
    fs::rename(&pending, output)?;
    #[cfg(unix)]
    File::open(parent(output))?.sync_all()?;
    Ok(JobSolveReport {
        solve_epoch: result.epoch,
        layer: result.layer,
        states: result.states,
        transitions: result.transitions,
        file_bytes: result.file_bytes()?,
        elapsed: started.elapsed(),
    })
}
