use super::{codec::*, *};
use crate::{
    format::Config,
    pack::{
        ExportOptions, PackReport, PartScope, Scope, SortLimits, Temporary,
        codec::Header as PartHeader, parent, staging::ArtifactBudget,
    },
    solve::Control,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct ShardExportOptions {
    pub pack: ExportOptions,
    pub sort: SortLimits,
    pub partition_bits: u8,
    pub artifact_bytes: u64,
    pub max_part_states: u64,
}
impl Default for ShardExportOptions {
    fn default() -> Self {
        Self {
            pack: ExportOptions::default(),
            sort: SortLimits::default(),
            partition_bits: 4,
            artifact_bytes: 1 << 30,
            max_part_states: 1_000_000,
        }
    }
}
impl ShardExportOptions {
    pub(crate) fn validate(&self, hash_bits: u8) -> Result<()> {
        self.pack.validate()?;
        self.sort.validate()?;
        if self.partition_bits > 16
            || self.partition_bits > hash_bits
            || self.artifact_bytes == 0
            || self.max_part_states == 0
        {
            return Err("shard bits must fit the source hash (0..16); artifact/part limits must be positive".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default)]
pub struct ShardReport {
    pub catalog_version: u8,
    pub states: u64,
    pub parts: u64,
    pub blocks: u64,
    pub file_bytes: u64,
    pub new_states: u64,
    pub reused_states: u64,
    pub new_parts: u64,
    pub reused_parts: u64,
    pub new_file_bytes: u64,
    pub reused_file_bytes: u64,
    pub max_part_states: u64,
    pub max_part_bytes: u64,
    pub source_root_covered: bool,
    pub transitions: u64,
    pub elapsed: Duration,
    pub peak_scratch_bytes: u64,
    pub scratch_bytes_written: u64,
    pub sort_initial_runs: u64,
    pub sort_merge_passes: u32,
    pub sort_max_open_runs: usize,
    pub sort_peak_live_runs: usize,
    pub sort_buffer_bytes: usize,
}
struct Generation {
    root: PathBuf,
    keep: bool,
}
impl Generation {
    fn new(parent: &Path) -> Result<(Self, [u8; 16])> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let id = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
                ^ ((u128::from(std::process::id())) << 96)
                ^ u128::from(SERIAL.fetch_add(1, Ordering::Relaxed)))
            .to_le_bytes();
            let root = generation_path(parent, id);
            match fs::create_dir(&root) {
                Ok(()) => return Ok((Self { root, keep: false }, id)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err("cannot create a unique shard generation".into())
    }
}
impl Drop for Generation {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
pub(crate) struct SetWriter {
    file: File,
    path: PathBuf,
    header: Catalog,
    pub budget: ArtifactBudget,
    blocks: u64,
    max_part_states: u64,
    max_part_bytes: u64,
    last_slot: Option<u64>,
    temporary: Temporary,
    generation: Generation,
    base: Option<Base>,
    reused: super::reuse::Summary,
}
impl SetWriter {
    pub fn config(&self) -> &Config {
        &self.header.config
    }
    pub fn new(
        path: &Path,
        config: Config,
        hash_bits: u8,
        edge_bound: u8,
        options: &ShardExportOptions,
    ) -> Result<Self> {
        let (generation, id) = Generation::new(parent(path))?;
        let temporary = Temporary::new(parent(path))?;
        let header = Catalog {
            version: 1,
            config: config.clone(),
            generation: id,
            states: 0,
            parts: 0,
            artifact_bytes: 0,
            edge_bound,
            bits: options.partition_bits,
            hash_bits,
            max_coins: 0,
            max_edges: 0,
            source_root_covered: false,
            anchor: config.root,
            block_entries: options.pack.block_entries,
        };
        let mut budget = ArtifactBudget::new(options.artifact_bytes);
        budget.reserve(header.catalog_bytes())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(temporary.0.join("catalog"))?;
        file.set_len(header.catalog_bytes())?;
        Ok(Self {
            file,
            path: path.into(),
            header,
            budget,
            blocks: 0,
            max_part_states: 0,
            max_part_bytes: 0,
            last_slot: None,
            temporary,
            generation,
            base: None,
            reused: Default::default(),
        })
    }
    pub fn inherit(&mut self, mut base: Base, control: &mut Control<'_>) -> Result<()> {
        self.header = Catalog {
            version: 2,
            generation: self.header.generation,
            edge_bound: self.header.edge_bound,
            ..base.header.clone()
        };
        let mut file = BufWriter::new(&mut self.file);
        file.seek(SeekFrom::Start(HEADER as u64))?;
        let mut end = HEADER as u64;
        self.reused = base.scan(control, |slot, d| {
            let offset = HEADER as u64 + slot * ENTRY;
            if offset != end {
                file.seek(SeekFrom::Start(offset))?;
            }
            file.write_all(&d.encode(&self.header, slot))?;
            end = offset + ENTRY;
            Ok(())
        })?;
        file.flush()?;
        drop(file);
        self.blocks = self.reused.blocks;
        self.max_part_states = self.reused.max_part_states;
        self.max_part_bytes = self.reused.max_part_bytes;
        self.last_slot = Some(base.header.slots() - 1);
        self.base = Some(base);
        Ok(())
    }
    pub fn first_layer(&self) -> u8 {
        self.base.as_ref().map_or(0, |b| b.bound() + 1)
    }
    pub fn reused_states(&self) -> u64 {
        self.reused.states
    }
    pub fn incremental(&self) -> bool {
        self.base.is_some()
    }
    pub fn slot(&self, bucket: &[u8]) -> Result<u64> {
        if bucket.len() != 9 || bucket[0] > self.header.edge_bound {
            return Err("source bucket is outside shard bounds".into());
        }
        let hash = u64::from_be_bytes(bucket[1..].try_into()?);
        if self.header.hash_bits < 64 && hash >> self.header.hash_bits != 0 {
            return Err("source bucket exceeds its hash width".into());
        }
        Ok((u64::from(bucket[0]) << self.header.bits)
            | u64::from(crate::pack::partition(
                hash,
                self.header.hash_bits,
                self.header.bits,
            )))
    }
    pub fn scope(&self, slot: u64) -> Result<PartScope> {
        self.header.scope(slot)
    }
    pub fn path(&self, slot: u64) -> Result<PathBuf> {
        let path = part_path(&self.generation.root, self.scope(slot)?);
        fs::create_dir_all(path.parent().expect("layer directory"))?;
        Ok(path)
    }
    pub fn staging_parent(&self) -> &Path {
        &self.generation.root
    }
    pub fn add(&mut self, slot: u64, report: &PackReport) -> Result<()> {
        if self.last_slot.is_some_and(|old| old >= slot) {
            return Err("shard source partitions are duplicated or out of order".into());
        }
        let path = self.path(slot)?;
        let mut file = File::open(path)?;
        let mut bytes = [0; 256];
        file.read_exact(&mut bytes)?;
        let h = PartHeader::decode(bytes, file.metadata()?.len(), self.header.config.branches)?;
        if h.scope != Scope::Part(self.scope(slot)?)
            || h.config != self.header.config
            || h.states != report.states
            || h.blocks != report.blocks
            || h.file_bytes != report.file_bytes
            || h.max_coins != report.max_coins
            || h.max_edges != report.max_edges
            || h.block_entries != self.header.block_entries
        {
            return Err("written shard header/coverage disagrees with its report".into());
        }
        let descriptor = Descriptor {
            generation: self.header.generation,
            states: h.states,
            blocks: h.blocks,
            bytes: h.file_bytes,
            header_crc: u64::from_le_bytes(bytes[184..192].try_into()?),
            max_coins: h.max_coins,
            max_edges: h.max_edges,
        };
        self.file
            .seek(SeekFrom::Start(HEADER as u64 + slot * ENTRY))?;
        self.file
            .write_all(&descriptor.encode(&self.header, slot))?;
        self.header.states = self
            .header
            .states
            .checked_add(h.states)
            .ok_or("shard state count overflow")?;
        self.header.parts += 1;
        self.blocks = self
            .blocks
            .checked_add(h.blocks)
            .ok_or("shard block count overflow")?;
        self.header.max_coins = self.header.max_coins.max(h.max_coins);
        self.header.max_edges = self.header.max_edges.max(h.max_edges);
        self.header.source_root_covered |= report.source_root_covered;
        self.header.anchor = if self.last_slot.is_none() {
            h.probe_root
        } else {
            greater(Some(self.header.anchor), h.probe_root).expect("nonempty shards")
        };
        self.max_part_states = self.max_part_states.max(h.states);
        self.max_part_bytes = self.max_part_bytes.max(h.file_bytes);
        self.last_slot = Some(slot);
        Ok(())
    }
    pub fn finish(
        mut self,
        expected: u64,
        control: &mut Control<'_>,
        started: Instant,
    ) -> Result<ShardReport> {
        if self.header.states == 0 || self.header.states != expected || !control.check() {
            return Err("shard export coverage/time check failed".into());
        }
        self.header.artifact_bytes = self
            .budget
            .bytes
            .checked_add(self.reused.bytes)
            .ok_or("catalog total size overflow")?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.header.encode())?;
        self.file.sync_all()?;
        #[cfg(unix)]
        File::open(&self.generation.root)?.sync_all()?;
        let test = ShardedPack::open_at(
            &self.temporary.0.join("catalog"),
            parent(&self.path),
            ShardOpenLimits {
                cache_bytes: 1 << 20,
                canonical_branches: self.header.config.branches,
                open_parts: 1,
            },
        )?;
        if self.base.is_some() {
            let verified = test.verify_new(self.first_layer(), control)?;
            if verified.states != self.header.states - self.reused.states
                || verified.parts != self.header.parts - self.reused.parts
                || verified.blocks != self.blocks - self.reused.blocks
            {
                return Err("incremental union verification coverage mismatch".into());
            }
        }
        drop(test);
        if !control.check() {
            return Err("shard export stopped before catalog publication".into());
        }
        drop(self.file);
        if let Some(base) = &self.base {
            base.unchanged(&self.path)?;
        }
        fs::rename(self.temporary.0.join("catalog"), &self.path)?;
        self.generation.keep = true;
        #[cfg(unix)]
        File::open(parent(&self.path))?.sync_all()?;
        Ok(ShardReport {
            catalog_version: self.header.version,
            states: self.header.states,
            parts: self.header.parts,
            blocks: self.blocks,
            file_bytes: self.header.artifact_bytes,
            new_states: self.header.states - self.reused.states,
            reused_states: self.reused.states,
            new_parts: self.header.parts - self.reused.parts,
            reused_parts: self.reused.parts,
            new_file_bytes: self.budget.bytes,
            reused_file_bytes: self.reused.bytes,
            max_part_states: self.max_part_states,
            max_part_bytes: self.max_part_bytes,
            source_root_covered: self.header.source_root_covered,
            transitions: control.transitions,
            elapsed: started.elapsed(),
            peak_scratch_bytes: 0,
            scratch_bytes_written: 0,
            sort_initial_runs: 0,
            sort_merge_passes: 0,
            sort_max_open_runs: 0,
            sort_peak_live_runs: 0,
            sort_buffer_bytes: 0,
        })
    }
}
