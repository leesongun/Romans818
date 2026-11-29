use super::{Scratch, Temporary, codec::*, normal_form, parent, staging::ArtifactBudget};
use crate::{
    Result, STATES, Store, WorkLimits,
    format::{Config, Phase, decode_key, decode_value, key},
    solve::{Control, evaluate},
};
use redb::ReadableTable;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub block_entries: u32,
    /// Publish a closed, solved lower prefix. Census must be complete.
    pub max_remaining: Option<u8>,
    pub work: WorkLimits,
}
impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            block_entries: 512,
            max_remaining: None,
            work: WorkLimits::default(),
        }
    }
}
impl ExportOptions {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.block_entries == 0 || self.block_entries > MAX_BLOCK {
            return Err("graph-pack block size must be 1..4096".into());
        }
        if self.max_remaining.is_some_and(|n| n > 100) {
            return Err("graph-pack remaining-edge bound must be 0..100".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct PackReport {
    pub states: u64,
    pub blocks: u64,
    pub file_bytes: u64,
    pub transitions: u64,
    pub elapsed: Duration,
    pub max_coins: u8,
    pub max_edges: u8,
    pub source_root_covered: bool,
}

/// Callers validate closure/Bellman values before passing sorted records here.
pub(crate) struct PackWriter {
    path: PathBuf,
    file: File,
    index: File,
    config: Config,
    scope: Scope,
    block_entries: usize,
    records: Vec<Record>,
    count: u64,
    blocks: u64,
    previous: Option<crate::format::DiskKey>,
    max_coins: u8,
    max_edges: u8,
    source_root_covered: bool,
    temporary: Temporary,
}
impl PackWriter {
    pub fn new(
        path: &Path,
        config: Config,
        block_entries: u32,
        scratch: &mut Scratch,
    ) -> Result<Self> {
        Self::scoped(path, config, block_entries, Scope::Closed, scratch, None)
    }
    pub fn scoped(
        path: &Path,
        config: Config,
        block_entries: u32,
        scope: Scope,
        scratch: &mut Scratch,
        budget: Option<&mut ArtifactBudget>,
    ) -> Result<Self> {
        if matches!(scope,Scope::Part(p) if !p.valid()) {
            return Err("invalid graph-part scope".into());
        }
        if block_entries == 0 || block_entries > MAX_BLOCK {
            return Err("graph-pack block size must be 1..4096".into());
        }
        let temporary = Temporary::new(parent(path))?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(temporary.0.join("data"))?;
        let index = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(temporary.0.join("index"))?;
        scratch.reserve(HEADER as u64)?;
        if let Some(budget) = budget {
            budget.reserve(HEADER as u64)?;
        }
        file.write_all(&[0; HEADER])?;
        let mut records = Vec::new();
        records.try_reserve_exact(block_entries as usize)?;
        Ok(Self {
            temporary,
            path: path.into(),
            file,
            index,
            config,
            scope,
            block_entries: block_entries as usize,
            records,
            count: 0,
            blocks: 0,
            previous: None,
            max_coins: 0,
            max_edges: 0,
            source_root_covered: false,
        })
    }
    pub fn push(&mut self, record: Record, scratch: &mut Scratch) -> Result<()> {
        self.push_scoped(record, scratch, None)
    }
    pub fn push_scoped(
        &mut self,
        record: Record,
        scratch: &mut Scratch,
        budget: Option<&mut ArtifactBudget>,
    ) -> Result<()> {
        let graph = decode_key(&record.key)?;
        score(graph, record.value)?;
        if matches!(self.scope,Scope::Part(p) if !p.contains(graph)) {
            return Err("graph is outside its part partition".into());
        }
        if self.previous.is_some_and(|p| p >= record.key) {
            return Err("graph-pack export source is not strictly sorted and unique".into());
        }
        let shape = graph.graph()?;
        self.max_coins = self.max_coins.max(shape.coins());
        self.max_edges = self.max_edges.max(shape.edge_count());
        self.source_root_covered |= graph == self.config.root;
        self.previous = Some(record.key);
        self.count = self
            .count
            .checked_add(1)
            .ok_or("graph-pack record count overflow")?;
        self.records.push(record);
        if self.records.len() == self.block_entries {
            self.flush(scratch, budget)?;
        }
        Ok(())
    }
    fn flush(&mut self, scratch: &mut Scratch, budget: Option<&mut ArtifactBudget>) -> Result<()> {
        if self.records.is_empty() {
            return Ok(());
        }
        let payload = encode_block(&self.records);
        let identity = identity(&self.config, self.scope);
        let mut index = Index {
            first: self.records[0].key,
            offset: self.file.stream_position()?,
            bytes: u32::try_from(payload.len())?,
            count: u32::try_from(self.records.len())?,
            crc: 0,
        };
        index.crc = index.payload_crc(identity, self.blocks, &payload);
        scratch.reserve(payload.len() as u64 + INDEX as u64)?;
        if let Some(budget) = budget {
            budget.reserve(payload.len() as u64)?;
        }
        self.file.write_all(&payload)?;
        self.file.seek(SeekFrom::Start(index.offset))?;
        let mut written = vec![0; payload.len()];
        self.file.read_exact(&mut written)?;
        if index.payload_crc(identity, self.blocks, &written) != index.crc
            || decode_block(&written, index.first, index.count)? != self.records
        {
            return Err("graph-pack block failed its write/read check".into());
        }
        self.index.write_all(&index.encode(identity, self.blocks))?;
        self.blocks += 1;
        self.records.clear();
        Ok(())
    }
    pub fn finish(
        self,
        expected: u64,
        control: &mut Control<'_>,
        started: Instant,
        scratch: &mut Scratch,
    ) -> Result<PackReport> {
        self.finish_scoped(expected, control, started, scratch, None)
    }
    pub fn finish_scoped(
        mut self,
        expected: u64,
        control: &mut Control<'_>,
        started: Instant,
        scratch: &mut Scratch,
        mut budget: Option<&mut ArtifactBudget>,
    ) -> Result<PackReport> {
        self.flush(scratch, budget.as_deref_mut())?;
        if self.count == 0 || self.count != expected || !control.check() {
            return Err("graph-pack export coverage/time check failed".into());
        }
        let index_offset = self.file.stream_position()?;
        let index_bytes = self
            .blocks
            .checked_mul(INDEX as u64)
            .ok_or("graph-pack index size overflow")?;
        if self.index.metadata()?.len() != index_bytes {
            return Err("graph-pack index spool length mismatch".into());
        }
        self.index.seek(SeekFrom::Start(0))?;
        scratch.reserve(index_bytes)?;
        if let Some(budget) = budget {
            budget.reserve(index_bytes)?;
        }
        let mut buffer = [0; 8192];
        let mut copied = 0;
        while copied < index_bytes {
            if !control.check() {
                return Err("graph-pack export stopped during index copy".into());
            }
            let amount = (index_bytes - copied).min(buffer.len() as u64) as usize;
            self.index.read_exact(&mut buffer[..amount])?;
            self.file.write_all(&buffer[..amount])?;
            copied += amount as u64;
        }
        let file_bytes = self.file.stream_position()?;
        let header = Header {
            scope: self.scope,
            config: self.config,
            states: self.count,
            blocks: self.blocks,
            index_offset,
            file_bytes,
            block_entries: self.block_entries as u32,
            max_coins: self.max_coins,
            max_edges: self.max_edges,
            source_root_covered: self.source_root_covered,
            probe_root: decode_key(&self.previous.expect("nonempty checked export"))?,
        };
        self.file.seek(SeekFrom::Start(0))?;
        scratch.rewrite(HEADER as u64)?;
        self.file.write_all(&header.encode())?;
        self.file.sync_all()?;
        if !control.check() {
            return Err("graph-pack export stopped before publication".into());
        }
        drop(self.file);
        drop(self.index);
        scratch.remove(&self.temporary.0.join("index"))?;
        fs::rename(self.temporary.0.join("data"), &self.path)?;
        scratch.release(file_bytes)?;
        #[cfg(unix)]
        File::open(parent(&self.path))?.sync_all()?;
        Ok(PackReport {
            states: self.count,
            blocks: self.blocks,
            file_bytes,
            transitions: control.transitions,
            elapsed: started.elapsed(),
            max_coins: self.max_coins,
            max_edges: self.max_edges,
            source_root_covered: self.source_root_covered,
        })
    }
}

impl Store {
    /// Revalidate and publish complete data or a closed solved lower prefix.
    pub fn export_pack(
        &self,
        path: impl AsRef<Path>,
        options: ExportOptions,
    ) -> Result<PackReport> {
        options.validate()?;
        let status = self.status()?;
        if status.phase == Phase::Census
            || (options.max_remaining.is_none() && status.phase != Phase::Complete)
        {
            return Err("graph store must finish verification before export".into());
        }
        if options.max_remaining.is_none()
            && (status.states > options.work.states || status.states > options.work.work)
        {
            return Err("graph-pack export exceeds its state/work budget".into());
        }
        let path = path.as_ref();
        if path.canonicalize().ok() == Some(self.path.canonicalize()?) {
            return Err("graph-pack output must differ from its source database".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&options.work);
        if !control.check() {
            return Err(format!("graph-pack export stopped: {}", control.stopped.unwrap()).into());
        }
        let mut scratch = Scratch::new(u64::MAX);
        let mut writer = PackWriter::new(
            path,
            self.config.clone(),
            options.block_entries,
            &mut scratch,
        )?;
        let transaction = self.db.begin_read()?;
        let states = transaction.open_table(STATES)?;
        let bound = [options.max_remaining.unwrap_or(100) + 1];
        let rows = if options.max_remaining.is_some() {
            states.range::<&[u8]>(..bound.as_slice())?
        } else {
            states.iter()?
        };
        let mut checked = 0;
        for row in rows {
            if checked >= options.work.states {
                return Err("graph-pack export exceeds its state budget".into());
            }
            if !control.graph() {
                return Err(
                    format!("graph-pack export stopped: {}", control.stopped.unwrap()).into(),
                );
            }
            let (encoded, value) = row?;
            let graph = decode_key(encoded.value())?;
            normal_form(&self.config, graph)?;
            let value =
                decode_value(value.value(), graph)?.ok_or("unsolved graph in export source")?;
            evaluate(
                &self.config,
                graph,
                |child| {
                    states
                        .get(key(child).as_slice())?
                        .map(|v| decode_value(v.value(), child))
                        .transpose()
                        .map(Option::flatten)
                },
                Some(value),
                &mut control,
            )?
            .ok_or_else(|| format!("graph-pack export stopped: {}", control.stopped.unwrap()))?;
            writer.push(
                Record {
                    key: key(graph),
                    value: i8::try_from(value.value)?,
                },
                &mut scratch,
            )?;
            checked += 1;
        }
        if options.max_remaining.is_none() && checked != status.states {
            return Err("graph-pack export coverage check failed".into());
        }
        writer.finish(checked, &mut control, started, &mut scratch)
    }
}
