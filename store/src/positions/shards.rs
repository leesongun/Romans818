use super::*;
use crate::{
    pack::sharded::{Base, PartSorter, SetWriter, ShardExportOptions, ShardReport},
    solve::Control,
};
use std::{path::Path, time::Instant};

impl PositionStore {
    /// Publish one immutable, globally verified catalog. Each edge/hash range
    /// is sorted independently, with separate scratch and artifact quotas.
    pub fn export_shards(
        &self,
        path: impl AsRef<Path>,
        options: ShardExportOptions,
    ) -> Result<ShardReport> {
        let _publisher = self
            .publication
            .lock()
            .map_err(|_| "shard publisher lock poisoned")?;
        self.publish_shards(path.as_ref(), options, false)
    }
    /// Reuse an immutable published prefix and validate only newly appended
    /// layers. Existing parts remain untouched and old readers retain them.
    pub fn extend_shards(
        &self,
        path: impl AsRef<Path>,
        options: ShardExportOptions,
    ) -> Result<ShardReport> {
        let _publisher = self
            .publication
            .lock()
            .map_err(|_| "shard publisher lock poisoned")?;
        self.publish_shards(path.as_ref(), options, true)
    }
    fn publish_shards(
        &self,
        path: &Path,
        options: ShardExportOptions,
        incremental: bool,
    ) -> Result<ShardReport> {
        options.validate(self.config.hash_bits)?;
        if path.canonicalize().ok() == Some(self.path.canonicalize()?) {
            return Err("shard catalog must differ from its source database".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&options.pack.work);
        if !control.check() {
            return Err(format!("shard export stopped: {}", control.stopped.unwrap()).into());
        }
        let tx = self.db.begin_read()?;
        let metadata = tx.open_table(META)?;
        let progress = Progress::decode(
            metadata
                .get(1)?
                .ok_or("missing position-store checkpoint")?
                .value(),
        )?;
        if progress.phase == Phase::Census
            || (options.pack.max_remaining.is_none() && progress.phase != Phase::Complete)
        {
            return Err("shard export requires a completed census and solved selected prefix; full export requires completed verification".into());
        }
        if !incremental
            && options.pack.max_remaining.is_none()
            && (progress.states > options.pack.work.states
                || progress.states > options.pack.work.work)
        {
            return Err("shard export exceeds its state/work budget".into());
        }
        let c = &self.config;
        let edge_bound = options
            .pack
            .max_remaining
            .unwrap_or(100)
            .min(c.graph.root.graph()?.edge_count());
        let states = tx.open_multimap_table(STATES)?;
        Epoch::read(&metadata)?.ensure_fresh(c, &progress, &states, edge_bound)?;
        let base = if incremental && path.try_exists()? {
            Some(Base::open(
                path,
                &c.graph,
                c.hash_bits,
                edge_bound,
                &options,
            )?)
        } else {
            None
        };
        if let Some(base) = base.as_ref() {
            if options.pack.max_remaining.is_none() && base.states() > progress.states {
                return Err("incremental base exceeds full source coverage".into());
            }
        }
        if base.as_ref().is_some_and(|b| b.bound() == edge_bound) {
            let base = base.unwrap();
            if options.pack.max_remaining.is_none() && base.states() != progress.states {
                return Err("incremental base does not cover the full source".into());
            }
            return base.noop_report(&mut control, started);
        }
        let mut set = SetWriter::new(path, c.graph.clone(), c.hash_bits, edge_bound, &options)?;
        if let Some(base) = base {
            set.inherit(base, &mut control)?;
        }
        let mut output = PartSorter::new(set, options.clone());
        let bound = [edge_bound + 1];
        let first = [output.first_layer()];
        for entry in states.range::<&[u8]>(first.as_slice()..bound.as_slice())? {
            let (bucket, values) = entry?;
            for value in values {
                output.prepare(bucket.value(), &mut control, started)?;
                let value = value?;
                let record = super::export::record(
                    c,
                    &states,
                    bucket.value(),
                    value.value(),
                    &mut control,
                    !output.incremental(),
                )?;
                output.push(record, &mut control)?;
            }
        }
        let total = output.states()?;
        if options.pack.max_remaining.is_none() && total != progress.states {
            return Err("shard source coverage mismatch".into());
        }
        drop(states);
        drop(metadata);
        drop(tx);
        output.finish(&mut control, started)
    }
}
