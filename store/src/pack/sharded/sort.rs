use super::{SetWriter, ShardExportOptions, ShardReport};
use crate::{
    Result,
    pack::{PackWriter, Record, Scope, Scratch, Sorter, Temporary},
    solve::Control,
};
use shark_engine::checksum;
use std::time::Instant;

struct Job {
    slot: u64,
    sorter: Sorter,
    count: u64,
    _directory: Temporary,
}
#[derive(Default)]
struct Sorting {
    runs: u64,
    passes: u32,
    open: usize,
    live: usize,
    buffer: usize,
}

/// Shared bounded publication staging for ordered edge/hash source records.
/// Source adapters retain responsibility for snapshot, epoch and value checks.
pub(crate) struct PartSorter {
    // Close sorter files before SetWriter removes the unpublished generation.
    job: Option<Job>,
    set: SetWriter,
    options: ShardExportOptions,
    scratch: Scratch,
    sorting: Sorting,
    checked: u64,
    ready: bool,
}
impl PartSorter {
    pub fn new(set: SetWriter, options: ShardExportOptions) -> Self {
        Self {
            set,
            scratch: Scratch::new(options.sort.scratch_bytes),
            options,
            job: None,
            sorting: Sorting::default(),
            checked: 0,
            ready: false,
        }
    }
    pub fn first_layer(&self) -> u8 {
        self.set.first_layer()
    }
    pub fn incremental(&self) -> bool {
        self.set.incremental()
    }
    pub fn states(&self) -> Result<u64> {
        self.checked
            .checked_add(self.set.reused_states())
            .ok_or_else(|| "incremental state count overflow".into())
    }
    pub fn prepare(
        &mut self,
        bucket: &[u8],
        control: &mut Control<'_>,
        started: Instant,
    ) -> Result<()> {
        if self.ready {
            return Err("previous shard record was not supplied".into());
        }
        if self.checked >= self.options.pack.work.states {
            return Err("shard export exceeds its state budget".into());
        }
        let slot = self.set.slot(bucket)?;
        if self.job.as_ref().is_some_and(|j| j.slot != slot) {
            if self.job.as_ref().unwrap().slot > slot {
                return Err("source partition order is invalid".into());
            }
            self.finish_part(control, started)?;
        }
        if self.job.is_none() {
            let directory = Temporary::new(self.set.staging_parent())?;
            let scope = self.set.scope(slot)?;
            let mut identity = checksum::update(0, &self.set.config().encode());
            identity = checksum::update(identity, &scope.generation);
            identity = checksum::update(identity, &slot.to_le_bytes());
            self.job = Some(Job {
                slot,
                sorter: Sorter::new(&directory.0, identity, self.options.sort.clone())?,
                count: 0,
                _directory: directory,
            });
        }
        if self.job.as_ref().unwrap().count >= self.options.max_part_states {
            return Err("shard export exceeds its per-part state cap; increase partition bits or the explicit cap".into());
        }
        self.ready = true;
        Ok(())
    }
    pub fn push(&mut self, record: Record, control: &mut Control<'_>) -> Result<()> {
        if !self.ready {
            return Err("shard record has no selected partition".into());
        }
        let job = self.job.as_mut().expect("prepared partition");
        job.sorter.push(record, control, &mut self.scratch)?;
        job.count += 1;
        self.checked += 1;
        self.ready = false;
        Ok(())
    }
    fn finish_part(&mut self, control: &mut Control<'_>, started: Instant) -> Result<()> {
        let Some(job) = self.job.take() else {
            return Ok(());
        };
        let sorted = job.sorter.finish(control, &mut self.scratch)?;
        let scope = Scope::Part(self.set.scope(job.slot)?);
        let path = self.set.path(job.slot)?;
        let mut writer = PackWriter::scoped(
            &path,
            self.set.config().clone(),
            self.options.pack.block_entries,
            scope,
            &mut self.scratch,
            Some(&mut self.set.budget),
        )?;
        sorted.stream(control, &mut self.scratch, |row, scratch| {
            writer.push_scoped(row, scratch, Some(&mut self.set.budget))
        })?;
        let report = writer.finish_scoped(
            job.count,
            control,
            started,
            &mut self.scratch,
            Some(&mut self.set.budget),
        )?;
        if self.scratch.pending() != 0 {
            return Err("shard scratch accounting did not return to zero".into());
        }
        self.set.add(job.slot, &report)?;
        self.sorting.runs = self
            .sorting
            .runs
            .checked_add(sorted.stats.initial_runs)
            .ok_or("shard sort counter overflow")?;
        self.sorting.passes = self.sorting.passes.max(sorted.stats.merge_passes);
        self.sorting.open = self.sorting.open.max(sorted.stats.max_open_runs);
        self.sorting.live = self.sorting.live.max(sorted.stats.peak_live_runs);
        self.sorting.buffer = self.sorting.buffer.max(sorted.stats.run_buffer_bytes);
        Ok(())
    }
    pub fn finish(mut self, control: &mut Control<'_>, started: Instant) -> Result<ShardReport> {
        if self.ready {
            return Err("last shard record was not supplied".into());
        }
        self.finish_part(control, started)?;
        let total = self.states()?;
        let mut report = self.set.finish(total, control, started)?;
        report.peak_scratch_bytes = self.scratch.peak;
        report.scratch_bytes_written = self.scratch.written;
        report.sort_initial_runs = self.sorting.runs;
        report.sort_merge_passes = self.sorting.passes;
        report.sort_max_open_runs = self.sorting.open;
        report.sort_peak_live_runs = self.sorting.live;
        report.sort_buffer_bytes = self.sorting.buffer;
        Ok(report)
    }
}
