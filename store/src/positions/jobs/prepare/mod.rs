//! Checkpointed preparation over the immutable post-census identities. Only
//! fully synced volumes enter the public manifest/listing prefix.
mod files;
mod format;
use super::{
    bundle::*,
    bundle_export::{Task, Volume},
    codec::*,
    *,
};
use crate::format::DiskKey;
use files::*;
use format::*;
use shark_engine::checksum;
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const MANIFEST_RESERVE: u64 = 2048;
#[derive(Clone, Debug)]
pub struct PrepareOptions {
    pub export: BundleExportOptions,
    pub seal_copy_bytes: u64,
}
impl Default for PrepareOptions {
    fn default() -> Self {
        Self {
            export: Default::default(),
            seal_copy_bytes: 16 << 20,
        }
    }
}
#[derive(Clone, Debug)]
pub struct PrepareReport {
    pub solve_epoch: u64,
    pub layer: u8,
    pub complete: bool,
    pub stopped: Stop,
    pub progressed: bool,
    pub prepared_states: u64,
    pub prior_states: u64,
    pub newly_prepared: u64,
    pub jobs: u64,
    pub published_states: u64,
    pub published_jobs: u64,
    pub volumes: u64,
    pub new_volumes: u64,
    pub copied_index_bytes: u64,
    pub attempted_work: u64,
    pub commits: u64,
    pub max_job_states: u64,
    pub max_volume_bytes: u64,
    pub peak_index_scratch_bytes: u64,
    pub artifact_bound: u64,
    pub journal_bytes: u64,
    /// Logical journal capacity replaced by a completed checkpoint this call.
    /// This does not measure filesystem blocks reclaimed.
    pub reclaimed_journal_bytes: u64,
    pub elapsed: Duration,
}
fn generation() -> Result<[u8; 16]> {
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let mut serial = SERIAL.load(Ordering::Relaxed);
    loop {
        let next = serial
            .checked_add(1)
            .ok_or("preparation generation counter exhausted")?;
        match SERIAL.compare_exchange_weak(serial, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(found) => serial = found,
        }
    }
    let nanos = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let mut b = [0; 16];
    b[..8].copy_from_slice(&nanos.to_le_bytes());
    b[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    b[12..].copy_from_slice(&serial.to_le_bytes());
    Ok(b)
}
fn check_source(
    c: &Context,
    p: &Checkpoint,
    source: &Progress,
    epoch: &Epoch,
    config: &Identity,
    mut require_cursor: impl FnMut(DiskKey) -> Result<()>,
) -> Result<()> {
    epoch.require(config, source, c.template.epoch)?;
    if c.template.config != *config
        || source.states != c.census
        || source.expanded != c.census
        || source.phase == Phase::Census
    {
        return Err("preparation source identity or census changed".into());
    }
    if !p.done {
        if source.solved < c.anchor_solved || source.solved > c.anchor_solved + p.sealed_rows {
            return Err("source advanced beyond the published preparation prefix".into());
        }
        if source.phase == Phase::Solve {
            if (source.solved == c.anchor_solved && source.cursor != c.anchor)
                || (source.solved > c.anchor_solved
                    && source
                        .cursor
                        .is_none_or(|cur| p.published.is_none_or(|last| cur > last)))
            {
                return Err("source cursor disagrees with the prepared prefix".into());
            }
        } else if source.solved != c.census
            || source.solved != c.anchor_solved + p.sealed_rows
            || p.rows != p.sealed_rows
        {
            return Err("source finished before preparation published its inputs".into());
        }
    }
    for saved in [c.anchor, p.last, p.published].into_iter().flatten() {
        require_cursor(saved)?;
    }
    Ok(())
}
fn start_sealing(p: &mut Checkpoint, v: &mut Volume, final_volume: bool) -> Result<()> {
    v.finish_task()?;
    v.header.index = v.file.stream_position()?;
    v.header.bytes = v.used;
    p.sealing = true;
    p.final_volume = final_volume;
    p.copied = 0;
    Ok(())
}
fn artifact_bound(p: &Checkpoint, volume: &Option<Volume>) -> u128 {
    let used = volume
        .as_ref()
        .map(|v| v.used)
        .or_else(|| p.active.as_ref().map(|a| a.used));
    u128::from(p.sealed_bytes)
        + u128::from(used.unwrap_or(0))
        + (u128::from(p.volumes) + u128::from(used.is_some())) * 26
        + u128::from(MANIFEST_RESERVE)
}
impl PositionStore {
    /// Resume preparation without relabeling the committed prefix. Consumers
    /// may ingest sealed volumes while later input volumes are still building.
    pub fn prepare_stream(
        &self,
        path: impl AsRef<Path>,
        options: PrepareOptions,
    ) -> Result<PrepareReport> {
        let _guard = self
            .publication
            .lock()
            .map_err(|_| "source operation lock poisoned")?;
        let tx = self.db.begin_read()?;
        let meta = tx.open_table(META)?;
        let source = Progress::decode(meta.get(1)?.ok_or("missing source checkpoint")?.value())?;
        let epoch = Epoch::read(&meta)?;
        epoch.validate(&self.config, &source)?;
        let states = tx.open_multimap_table(STATES)?;
        prepare_rows(
            PreparationSource {
                config: &self.config,
                progress: &source,
                epoch: &epoch,
                cache: self.cache_bytes,
            },
            |p| index::next(&states, &self.config, p),
            |saved| {
                let (bucket, rank) = crate::positions::format::cursor(&saved)?;
                let mut found = 0;
                for value in states.get(bucket.as_slice())? {
                    let value = value?;
                    if self.config.rank(bucket, value.value())? == rank {
                        self.config.decode_row(bucket, value.value())?;
                        found += 1;
                    }
                }
                if found != 1 {
                    return Err("preparation cursor is missing or duplicated".into());
                }
                Ok(())
            },
            path.as_ref(),
            options,
        )
    }
}

pub(in crate::positions) struct PreparationSource<'a> {
    pub config: &'a Identity,
    pub progress: &'a Progress,
    pub epoch: &'a Epoch,
    pub cache: usize,
}
pub(in crate::positions) fn prepare_rows(
    source: PreparationSource<'_>,
    mut next: impl FnMut(&Progress) -> Result<Option<crate::positions::format::Row>>,
    mut require_cursor: impl FnMut(DiskKey) -> Result<()>,
    path: &Path,
    options: PrepareOptions,
) -> Result<PrepareReport> {
    let PreparationSource {
        config,
        progress: source,
        epoch,
        cache,
    } = source;
    let o = &options.export.jobs;
    if !(1..=4096).contains(&o.work.batch_states)
        || o.partition_bits > 16
        || o.partition_bits > config.hash_bits
        || o.task_states == 0
        || o.max_tasks == 0
        || o.artifact_bytes == 0
        || !(544..=1 << 40).contains(&options.export.volume_bytes)
        || options.export.index_scratch_bytes < INDEX
        || options.seal_copy_bytes == 0
    {
        return Err("invalid preparation layout or resource limits".into());
    }
    let started = Instant::now();
    let mut control = Control::new(&o.work);
    checked(&mut control)?;
    let created = !path.try_exists()?;
    let (journal, mut p) = if !created {
        Journal::open(path, config.graph.branches, cache)?
    } else {
        if source.phase != Phase::Solve || source.expanded != source.states {
            return Err("preparation requires a completed census and an unsolved layer".into());
        }
        let first = next(source)?.ok_or("no unsolved preparation layer")?;
        if options.export.volume_bytes < 544 + config.width(first.bucket[0]) as u64 {
            return Err("preparation volume cannot hold one input row".into());
        }
        Journal::create(
            path,
            Context {
                template: Header {
                    kind: Kind::Job,
                    config: config.clone(),
                    generation: generation()?,
                    epoch: epoch.number,
                    layer: first.bucket[0],
                    bits: o.partition_bits,
                    prefix: 0,
                    states: 0,
                    ordinal: 0,
                    payload_crc: 0,
                    job_header_crc: 0,
                    job_payload_crc: 0,
                    transitions: 0,
                },
                volume_bytes: options.export.volume_bytes,
                index_bytes: options.export.index_scratch_bytes,
                task_states: o.task_states,
                census: source.states,
                anchor_solved: source.solved,
                anchor: source.cursor,
            },
            cache,
        )?
    };
    let c = journal.context.clone();
    if !c.matches(&options) {
        return Err("preparation layout differs from its checkpoint".into());
    }
    check_source(&c, &p, source, epoch, config, &mut require_cursor)?;
    let initial = p.clone();
    let initial_encoded = p.encode(&c);
    let mut commits = 0;
    let mut copied = 0;
    if !p.done {
        let mut volume = recover(&journal, &p)?;
        let mut dirty = false;
        let mut batch = 0;
        while !p.done && control.check() {
            if artifact_bound(&p, &volume) > u128::from(o.artifact_bytes) {
                control.stopped = Some(Stop::ArtifactBudget);
                break;
            }
            if p.rows > o.work.states {
                control.stopped = Some(Stop::StateBudget);
                break;
            }
            if p.jobs > o.max_tasks {
                control.stopped = Some(Stop::TaskBudget);
                break;
            }
            if p.sealing {
                let a = p
                    .active
                    .as_ref()
                    .ok_or("missing preparation seal checkpoint")?;
                let left = a.header.jobs * INDEX - p.copied;
                if left == 0 {
                    if dirty {
                        save_files(&journal, &mut p, &mut volume)?;
                        commits += 1;
                        dirty = false;
                    }
                    publish(&journal, &mut p, volume.take())?;
                    commits += 1;
                    batch = 0;
                    continue;
                }
                if copied == options.seal_copy_bytes {
                    control.stopped = Some(Stop::IoBudget);
                    break;
                }
                let v = volume.as_mut().ok_or("missing preparation index staging")?;
                v.index.flush()?;
                let mut input = File::open(&v.index_path)?;
                input.seek(SeekFrom::Start(p.copied))?;
                let mut buffer = [0; 65536];
                let n = left
                    .min(buffer.len() as u64)
                    .min(options.seal_copy_bytes - copied) as usize;
                input.read_exact(&mut buffer[..n])?;
                v.file.seek(SeekFrom::Start(v.header.index + p.copied))?;
                v.file.write_all(&buffer[..n])?;
                p.copied += n as u64;
                copied += n as u64;
                save_files(&journal, &mut p, &mut volume)?;
                commits += 1;
                dirty = false;
                continue;
            }
            let mut cursor = source.clone();
            cursor.phase = Phase::Solve;
            cursor.cursor = p.last.or(c.anchor);
            let next = next(&cursor)?;
            if next
                .as_ref()
                .is_none_or(|row| row.bucket[0] != c.template.layer)
            {
                if let Some(v) = &mut volume {
                    start_sealing(&mut p, v, true)?;
                    save_files(&journal, &mut p, &mut volume)?;
                    commits += 1;
                    dirty = false;
                } else {
                    p.done = true;
                    journal.save(&p)?;
                    commits += 1;
                }
                continue;
            }
            let row = next.unwrap();
            let bytes = &row.encoded[..row.encoded.len() - 1];
            let prefix = crate::pack::partition(
                u64::from_be_bytes(row.bucket[1..].try_into()?),
                config.hash_bits,
                o.partition_bits,
            );
            if let Some(v) = &mut volume {
                if v.task
                    .as_ref()
                    .is_some_and(|t| t.header.prefix != prefix || t.header.states == c.task_states)
                {
                    v.finish_task()?;
                    dirty = true;
                }
                let overhead = if v.task.is_none() {
                    HEADER as u64 + INDEX
                } else {
                    0
                };
                if v.used + overhead + bytes.len() as u64 > c.volume_bytes
                    || (v.task.is_none() && (v.header.jobs + 1) * INDEX > c.index_bytes)
                {
                    start_sealing(&mut p, v, false)?;
                    save_files(&journal, &mut p, &mut volume)?;
                    commits += 1;
                    dirty = false;
                    continue;
                }
            }
            if p.rows == o.work.states {
                control.stopped = Some(Stop::StateBudget);
                break;
            }
            let new_task = volume.as_ref().is_none_or(|v| v.task.is_none());
            if new_task && p.jobs == o.max_tasks {
                control.stopped = Some(Stop::TaskBudget);
                break;
            }
            let extra = bytes.len() as u64
                + if volume.is_none() {
                    HEADER as u64 + 26
                } else {
                    0
                }
                + if new_task { HEADER as u64 + INDEX } else { 0 };
            if artifact_bound(&p, &volume) + u128::from(extra) > u128::from(o.artifact_bytes) {
                control.stopped = Some(Stop::ArtifactBudget);
                break;
            }
            if !control.graph() {
                break;
            }
            if row.value.is_some() && !epoch.active {
                return Err("solved source row above preparation publication cursor".into());
            }
            crate::pack::normal_form(&config.graph, row.canonical.key)?;
            if volume.is_none() {
                volume = Some(new_volume(&journal, &p)?);
            }
            let v = volume.as_mut().unwrap();
            let mut unlimited = Budget::new(u64::MAX);
            if v.task.is_none() {
                v.begin(c.template.clone(), prefix, p.jobs, &mut unlimited)?;
                p.jobs += 1;
            }
            v.push(bytes, &mut unlimited)?;
            p.rows += 1;
            p.last = Some(row.cursor());
            dirty = true;
            batch += 1;
            if batch == o.work.batch_states {
                save_files(&journal, &mut p, &mut volume)?;
                commits += 1;
                dirty = false;
                batch = 0;
            }
        }
        if dirty {
            save_files(&journal, &mut p, &mut volume)?;
            commits += 1;
        }
    }
    write_manifest(&journal.root, &c, &p)?;
    if p.done {
        // A crash after the last checkpoint but before staging cleanup still
        // leaves a complete layer. Recover only its owned staging/listing.
        recover(&journal, &p)?;
    }
    let (journal_bytes, reclaimed_journal_bytes) = journal.finish(&p)?;
    Ok(PrepareReport {
        solve_epoch: c.template.epoch,
        layer: c.template.layer,
        complete: p.done,
        stopped: if p.done {
            Stop::Complete
        } else {
            control.stopped.unwrap_or(Stop::WorkBudget)
        },
        progressed: created || p.encode(&c) != initial_encoded || reclaimed_journal_bytes != 0,
        prepared_states: p.rows,
        prior_states: initial.rows,
        newly_prepared: p.rows - initial.rows,
        jobs: p.jobs,
        published_states: p.sealed_rows,
        published_jobs: p.sealed_jobs,
        volumes: p.volumes,
        new_volumes: p.volumes - initial.volumes,
        copied_index_bytes: copied,
        attempted_work: control.work,
        commits,
        max_job_states: p.max_task,
        max_volume_bytes: p.max_volume,
        peak_index_scratch_bytes: p.peak_index,
        artifact_bound: u64::try_from(p.artifact_bound())?,
        journal_bytes,
        reclaimed_journal_bytes,
        elapsed: started.elapsed(),
    })
}
