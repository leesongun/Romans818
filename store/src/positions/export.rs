use super::{index, *};
use crate::{
    format::key,
    pack::{
        ExportOptions, PackReport, PackWriter, Record, Scratch, SortLimits, SortStats, Sorter,
        Temporary, normal_form, parent,
    },
    solve::{Control, evaluate},
};
use shark_engine::{checksum, topology::census::ReducedValue};
use std::{path::Path, time::Instant};

pub(super) fn validated_record(
    c: &super::format::Identity,
    states: &impl redb::ReadableMultimapTable<&'static [u8], &'static [u8]>,
    bucket: &[u8],
    bytes: &[u8],
    control: &mut Control<'_>,
) -> Result<Record> {
    record(c, states, bucket, bytes, control, true)
}
pub(super) fn record(
    c: &super::format::Identity,
    states: &impl redb::ReadableMultimapTable<&'static [u8], &'static [u8]>,
    bucket: &[u8],
    bytes: &[u8],
    control: &mut Control<'_>,
    recompute: bool,
) -> Result<Record> {
    if !control.graph() {
        return Err(format!("position-pack export stopped: {}", control.stopped.unwrap()).into());
    }
    let row = c.decode_row(bucket.try_into()?, bytes)?;
    let graph = row.canonical.key;
    normal_form(&c.graph, graph)?;
    index::lookup(states, c, graph)?.ok_or("position-pack lost a source identity")?;
    let value = row
        .value
        .ok_or("unsolved graph in position export source")?;
    if recompute {
        evaluate(
            &c.graph,
            graph,
            |child| {
                Ok(index::lookup(states, c, child)?
                    .and_then(|r| r.value)
                    .map(|value| ReducedValue { value, best: None }))
            },
            Some(ReducedValue { value, best: None }),
            control,
        )?
        .ok_or_else(|| format!("position-pack export stopped: {}", control.stopped.unwrap()))?;
    }
    Ok(Record {
        key: key(graph),
        value: i8::try_from(value)?,
    })
}

#[derive(Clone, Debug, Default)]
pub struct PositionExportOptions {
    pub pack: ExportOptions,
    pub sort: SortLimits,
}
#[derive(Clone, Debug)]
pub struct PositionPackReport {
    pub pack: PackReport,
    pub sort: SortStats,
}

impl PositionStore {
    /// Reconstruct and revalidate a consistent source snapshot, externally sort
    /// its full identities, then publish an ordinary read-only graph pack.
    pub fn export_pack(
        &self,
        path: impl AsRef<Path>,
        options: PositionExportOptions,
    ) -> Result<PositionPackReport> {
        options.pack.validate()?;
        options.sort.validate()?;
        let path = path.as_ref();
        if path.canonicalize().ok() == Some(self.path.canonicalize()?) {
            return Err("graph-pack output must differ from its source database".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&options.pack.work);
        if !control.check() {
            return Err(
                format!("position-pack export stopped: {}", control.stopped.unwrap()).into(),
            );
        }
        let tx = self.db.begin_read()?;
        let meta = tx.open_table(META)?;
        let progress = Progress::decode(
            meta.get(1)?
                .ok_or("missing position-store checkpoint")?
                .value(),
        )?;
        if progress.phase == Phase::Census
            || (options.pack.max_remaining.is_none() && progress.phase != Phase::Complete)
        {
            return Err("position store must finish verification before full export".into());
        }
        if options.pack.max_remaining.is_none()
            && (progress.states > options.pack.work.states
                || progress.states > options.pack.work.work)
        {
            return Err("position-pack export exceeds its state/work budget".into());
        }
        let c = &self.config;
        let states = tx.open_multimap_table(STATES)?;
        Epoch::read(&meta)?.ensure_fresh(
            c,
            &progress,
            &states,
            options
                .pack
                .max_remaining
                .unwrap_or(100)
                .min(c.graph.root.graph()?.edge_count()),
        )?;
        let temporary = Temporary::new(parent(path))?;
        let mut scratch = Scratch::new(options.sort.scratch_bytes);
        let mut sorter = Sorter::new(
            &temporary.0,
            checksum::update(0, &c.graph.encode()),
            options.sort,
        )?;
        let bound = [options.pack.max_remaining.unwrap_or(100) + 1];
        let rows = states.range::<&[u8]>(..bound.as_slice())?;
        let mut checked = 0;
        for entry in rows {
            let (bucket, values) = entry?;
            for value in values {
                if checked >= options.pack.work.states {
                    return Err("position-pack export exceeds its state budget".into());
                }
                let value = value?;
                let record =
                    validated_record(c, &states, bucket.value(), value.value(), &mut control)?;
                sorter.push(record, &mut control, &mut scratch)?;
                checked += 1;
            }
        }
        if options.pack.max_remaining.is_none() && checked != progress.states {
            return Err("position-pack source coverage mismatch".into());
        }
        drop(states);
        drop(meta);
        drop(tx);
        let sorted = sorter.finish(&mut control, &mut scratch)?;
        let mut writer = PackWriter::new(
            path,
            c.graph.clone(),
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
}
