use super::*;
use crate::{
    format::key,
    pack::sharded::{Base, PartSorter, SetWriter, ShardExportOptions, ShardReport},
    pack::{ExportOptions, PackWriter, Record, Scratch, Sorter, Temporary, normal_form, parent},
    positions::{PositionExportOptions, PositionPackReport},
};
use shark_engine::{checksum, topology::census::ReducedValue};

impl ShardedPositionStore {
    fn publication_source(&self, options: &ExportOptions) -> Result<(Progress, u8)> {
        let (p, epoch, pending) = self.metadata()?;
        epoch.validate(&self.config, &p)?;
        if pending.is_some()
            || p.phase == Phase::Census
            || p.expanded != p.states
            || options.max_remaining.is_none() && p.phase != Phase::Complete
        {
            return Err("mutable publication requires clean completed census and solved selected rows; full export requires completed verification".into());
        }
        let bound = options
            .max_remaining
            .unwrap_or(100)
            .min(self.config.graph.root.graph()?.edge_count());
        if epoch.active {
            let fresh = if p.cursor.is_none() {
                None
            } else {
                Some(
                    self.next(&p)?
                        .map_or(self.config.graph.root.graph()?.edge_count(), |r| {
                            r.bucket[0].saturating_sub(1)
                        }),
                )
            };
            if fresh.is_none_or(|e| bound > e) {
                return Err(
                    "mutable publication includes scores not recomputed in this solve epoch".into(),
                );
            }
        }
        Ok((p, bound))
    }
    pub(super) fn publication_path(&self, path: &Path) -> Result<()> {
        let absolute = parent(path).canonicalize()?.join(
            path.file_name()
                .ok_or("publication output needs a filename")?,
        );
        if absolute.starts_with(&self.root)
            || path.canonicalize().is_ok_and(|p| p.starts_with(&self.root))
        {
            return Err("publication output must be outside the mutable source directory".into());
        }
        Ok(())
    }
    fn publication_record(
        &self,
        row: Row,
        control: &mut Control<'_>,
        recompute: bool,
    ) -> Result<Record> {
        if !control.graph() {
            return Err(
                format!("mutable publication stopped: {}", control.stopped.unwrap()).into(),
            );
        }
        let graph = row.canonical.key;
        normal_form(&self.config.graph, graph)?;
        self.lookup(graph)?
            .ok_or("mutable publication lost a source graph")?;
        let value = row.value.ok_or("unsolved row in mutable publication")?;
        if recompute {
            evaluate(
                &self.config.graph,
                graph,
                |child| {
                    Ok(self
                        .lookup(child)?
                        .and_then(|r| r.value)
                        .map(|value| ReducedValue { value, best: None }))
                },
                Some(ReducedValue { value, best: None }),
                control,
            )?
            .ok_or_else(|| format!("mutable publication stopped: {}", control.stopped.unwrap()))?;
        }
        Ok(Record {
            key: key(graph),
            value: i8::try_from(value)?,
        })
    }
    /// Quiesce source writes and stream revalidated rows directly into a bounded
    /// external sort. No intermediate single-file solving index is constructed.
    pub fn export_pack(
        &self,
        path: impl AsRef<Path>,
        options: PositionExportOptions,
    ) -> Result<PositionPackReport> {
        options.pack.validate()?;
        options.sort.validate()?;
        let path = path.as_ref();
        self.publication_path(path)?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let started = Instant::now();
        let mut control = Control::new(&options.pack.work);
        if !control.check() {
            return Err("mutable publication cancelled or out of time".into());
        }
        let (progress, bound) = self.publication_source(&options.pack)?;
        if options.pack.max_remaining.is_none()
            && (progress.states > options.pack.work.states
                || progress.states > options.pack.work.work)
        {
            return Err("mutable publication exceeds its state/work budget".into());
        }
        let temporary = Temporary::new(parent(path))?;
        let mut scratch = Scratch::new(options.sort.scratch_bytes);
        let mut sorter = Sorter::new(
            &temporary.0,
            checksum::update(0, &self.config.graph.encode()),
            options.sort,
        )?;
        let mut scan = Progress::new();
        scan.phase = Phase::Solve;
        let mut checked = 0;
        while let Some(row) = self.next_range(&scan, 0, bound)? {
            if checked >= options.pack.work.states {
                return Err("mutable publication exceeds its state budget".into());
            }
            scan.cursor = Some(row.cursor());
            let record = self.publication_record(row, &mut control, true)?;
            sorter.push(record, &mut control, &mut scratch)?;
            checked += 1;
        }
        if options.pack.max_remaining.is_none() && checked != progress.states {
            return Err("mutable publication coverage mismatch".into());
        }
        let sorted = sorter.finish(&mut control, &mut scratch)?;
        let mut writer = PackWriter::new(
            path,
            self.config.graph.clone(),
            options.pack.block_entries,
            &mut scratch,
        )?;
        sorted.stream(&mut control, &mut scratch, |row, scratch| {
            writer.push(row, scratch)
        })?;
        let pack = writer.finish(checked, &mut control, started, &mut scratch)?;
        let mut sort = sorted.stats;
        sort.peak_scratch_bytes = scratch.peak;
        sort.scratch_bytes_written = scratch.written;
        Ok(PositionPackReport { pack, sort })
    }
    /// Publish complete data or a closed solved prefix, sorting one output
    /// edge/hash partition at a time. Input and output routes can differ.
    pub fn export_shards(
        &self,
        path: impl AsRef<Path>,
        options: ShardExportOptions,
    ) -> Result<ShardReport> {
        self.publish_shards(path.as_ref(), options, false)
    }
    /// Preserve older immutable readers and reuse their verified lower parts.
    pub fn extend_shards(
        &self,
        path: impl AsRef<Path>,
        options: ShardExportOptions,
    ) -> Result<ShardReport> {
        self.publish_shards(path.as_ref(), options, true)
    }
    fn publish_shards(
        &self,
        path: &Path,
        options: ShardExportOptions,
        incremental: bool,
    ) -> Result<ShardReport> {
        options.validate(self.config.hash_bits)?;
        self.publication_path(path)?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let started = Instant::now();
        let mut control = Control::new(&options.pack.work);
        if !control.check() {
            return Err("mutable publication cancelled or out of time".into());
        }
        let (progress, bound) = self.publication_source(&options.pack)?;
        if !incremental
            && options.pack.max_remaining.is_none()
            && (progress.states > options.pack.work.states
                || progress.states > options.pack.work.work)
        {
            return Err("mutable publication exceeds its state/work budget".into());
        }
        let base = if incremental && path.try_exists()? {
            Some(Base::open(
                path,
                &self.config.graph,
                self.config.hash_bits,
                bound,
                &options,
            )?)
        } else {
            None
        };
        if let Some(base) = base.as_ref() {
            if options.pack.max_remaining.is_none() && base.states() > progress.states {
                return Err("incremental base exceeds mutable source coverage".into());
            }
        }
        if base.as_ref().is_some_and(|b| b.bound() == bound) {
            let base = base.unwrap();
            if options.pack.max_remaining.is_none() && base.states() != progress.states {
                return Err("incremental base does not cover the full mutable source".into());
            }
            return base.noop_report(&mut control, started);
        }
        let mut set = SetWriter::new(
            path,
            self.config.graph.clone(),
            self.config.hash_bits,
            bound,
            &options,
        )?;
        if let Some(base) = base {
            set.inherit(base, &mut control)?;
        }
        let mut output = PartSorter::new(set, options.clone());
        let mut scan = Progress::new();
        scan.phase = Phase::Solve;
        while let Some(row) = self.next_range(&scan, output.first_layer(), bound)? {
            output.prepare(&row.bucket, &mut control, started)?;
            scan.cursor = Some(row.cursor());
            let record = self.publication_record(row, &mut control, !output.incremental())?;
            output.push(record, &mut control)?;
        }
        if options.pack.max_remaining.is_none() && output.states()? != progress.states {
            return Err("mutable shard publication coverage mismatch".into());
        }
        output.finish(&mut control, started)
    }
}
