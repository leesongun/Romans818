//! Hash/layer-sharded mutable index. A control-database redo journal fences
//! partially applied cross-file batches from exact reads and checkpoint advance.
mod backend;
mod export;
mod format;
mod jobs;
mod journal;
mod plan;
mod shards;
mod solve;
mod source;

use super::{
    format::{Bucket, Identity, Row, UNSOLVED, cursor},
    recovery::Epoch,
};
use crate::{
    Phase, Result, Status, Stop, WorkLimits,
    format::{Config, Progress},
    solve::{Control, evaluate},
};
use format::*;
pub use jobs::{MutableBundleIngestReport, MutableJobIngestReport};
use redb::{Database, Durability, ReadableTable, ReadableTableMetadata, TableDefinition};
use shark_engine::{
    BoardSize,
    topology::{Graph, GraphKey, capture::Normalization},
};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

const META: TableDefinition<u8, &[u8]> = TableDefinition::new("r818_mutable_meta_v1");
const PARTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_mutable_parts_v1");
const TARGETS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_mutable_targets_v1");
const WRITES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_mutable_writes_v1");
const ACKS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_mutable_acks_v1");
const ROWS: TableDefinition<&[u8], u8> = TableDefinition::new("r818_mutable_rows_v1");
const SHARD_META: TableDefinition<u8, &[u8]> = TableDefinition::new("r818_mutable_shard_v1");
const MAX_JOURNAL: u64 = 16 << 20;

#[derive(Clone, Copy, Debug)]
pub struct MutableOpenLimits {
    /// Aggregate cache ceiling, including the control cache (at least 1 MiB).
    pub cache_bytes: usize,
    pub open_shards: usize,
    pub canonical_branches: u64,
    pub shard_file_bytes: u64,
    pub control_file_bytes: u64,
}
impl Default for MutableOpenLimits {
    fn default() -> Self {
        Self {
            cache_bytes: 16 << 20,
            open_shards: 4,
            canonical_branches: 256,
            shard_file_bytes: 1 << 30,
            control_file_bytes: 1 << 30,
        }
    }
}
impl MutableOpenLimits {
    fn validate(self) -> Result<()> {
        if !(2 << 20..=1 << 30).contains(&self.cache_bytes)
            || !(1..=64).contains(&self.open_shards)
            || self.cache_bytes / (self.open_shards + 1) < 1 << 20
            || self.shard_file_bytes < 256 << 10
            || self.control_file_bytes < 256 << 10
        {
            return Err("mutable caches need at least 1 MiB per open shard plus control; file caps must be at least 256 KiB".into());
        }
        Ok(())
    }
    fn each(self) -> usize {
        self.cache_bytes / (self.open_shards + 1)
    }
}
#[derive(Clone, Debug)]
pub struct MutableLimits {
    pub work: WorkLimits,
    pub apply_shards: u64,
    pub journal_bytes: u64,
    pub shard_rows: u64,
}
impl Default for MutableLimits {
    fn default() -> Self {
        Self {
            work: WorkLimits::default(),
            apply_shards: 64,
            journal_bytes: MAX_JOURNAL,
            shard_rows: 100_000_000,
        }
    }
}
#[derive(Debug)]
pub struct MutableStatus {
    pub source: Status,
    pub partition_bits: u8,
    pub shards: u64,
    pub pending: bool,
    pub pending_targets: u64,
    pub pending_writes: u64,
    pub journal_bytes: u64,
    pub max_open_shards: usize,
    pub peak_open_shards: usize,
    pub shard_file_cap: u64,
    pub max_record_bytes: usize,
}
#[derive(Debug)]
pub struct MutableReport {
    pub status: MutableStatus,
    pub stopped: Stop,
    pub work: u64,
    pub transitions: u64,
    pub applied_shards: u64,
    pub committed_source_rows: u64,
    pub elapsed: Duration,
}
struct Pool {
    entries: VecDeque<(Part, Database)>,
    peak: usize,
}
pub struct ShardedPositionStore {
    db: Database,
    config: Identity,
    layout: Layout,
    root: PathBuf,
    limits: MutableOpenLimits,
    pool: Mutex<Pool>,
    gate: Mutex<()>,
}

impl ShardedPositionStore {
    pub fn create(
        path: impl AsRef<Path>,
        size: BoardSize,
        drawn: u64,
        normalization: Normalization,
        bits: u8,
        limits: MutableOpenLimits,
    ) -> Result<Self> {
        Self::create_with_hash_bits(path, size, drawn, normalization, bits, 64, limits)
    }
    pub fn create_with_hash_bits(
        path: impl AsRef<Path>,
        size: BoardSize,
        drawn: u64,
        normalization: Normalization,
        bits: u8,
        hash_bits: u8,
        limits: MutableOpenLimits,
    ) -> Result<Self> {
        limits.validate()?;
        if bits > 16 || bits > hash_bits || hash_bits > 64 {
            return Err("invalid mutable hash routing".into());
        }
        let graph = Config::new(
            Graph::from_drawn(size, drawn)?,
            normalization,
            limits.canonical_branches,
        )?;
        let (_, core_drawn) = normalization.apply_drawn(size, drawn, graph.branches)?;
        let config = Identity {
            version: 1,
            graph,
            size,
            drawn,
            core_drawn,
            hash_bits,
        };
        config.validate(limits.canonical_branches)?;
        let path = path.as_ref();
        if path.try_exists()? {
            return Err("new mutable store directory must not exist; open it to resume".into());
        }
        let mut generation = [0; 16];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let mut serial = SERIAL.load(std::sync::atomic::Ordering::Relaxed);
        loop {
            let next = serial
                .checked_add(1)
                .ok_or("mutable source generation counter exhausted")?;
            match SERIAL.compare_exchange_weak(
                serial,
                next,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(found) => serial = found,
            }
        }
        generation[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
        generation[8..12].copy_from_slice(&std::process::id().to_le_bytes());
        generation[12..].copy_from_slice(&serial.to_le_bytes());
        let layout = Layout {
            base: config.clone(),
            generation,
            bits,
        };
        let temporary = crate::pack::Temporary::new(crate::pack::parent(path))?;
        std::fs::create_dir(temporary.0.join("parts"))?;
        let db = backend::database(
            &temporary.0.join("control.r818db"),
            limits.each(),
            limits.control_file_bytes,
            true,
        )?;
        let row = config.decode_row(
            config.bucket(config.graph.root),
            &config.encode_row(core_drawn, None)?,
        )?;
        let p = layout.part(row.bucket);
        let key = layout.key(row.bucket, row.rank);
        {
            let store = Self {
                db,
                config: config.clone(),
                layout: layout.clone(),
                root: temporary.0.clone(),
                limits,
                pool: Mutex::new(Pool {
                    entries: VecDeque::new(),
                    peak: 0,
                }),
                gate: Mutex::new(()),
            };
            store.with_part(p, true, |db| {
                let tx = db.begin_write()?;
                {
                    tx.open_table(ROWS)?.insert(key.as_slice(), UNSOLVED)?;
                    tx.open_table(SHARD_META)?.insert(
                        1,
                        Stats {
                            rows: 1,
                            ..Default::default()
                        }
                        .encode()
                        .as_slice(),
                    )?;
                }
                tx.commit()?;
                Ok(())
            })?;
            let mut tx = store.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            {
                let mut meta = tx.open_table(META)?;
                meta.insert(0, config.encode().as_slice())?;
                meta.insert(1, Progress::new().encode().as_slice())?;
                meta.insert(3, layout.encode().as_slice())?;
                meta.insert(5, 0u64.to_le_bytes().as_slice())?;
                tx.open_table(PARTS)?.insert(
                    p.as_slice(),
                    Stats {
                        rows: 1,
                        ..Default::default()
                    }
                    .encode()
                    .as_slice(),
                )?;
            }
            tx.commit()?;
        }
        backend::sync_dir(&temporary.0)?;
        if path.try_exists()? {
            return Err("mutable destination appeared during creation".into());
        }
        std::fs::rename(&temporary.0, path)?;
        backend::sync_dir(crate::pack::parent(path))?;
        Self::open(path, limits)
    }
    pub fn open(path: impl AsRef<Path>, limits: MutableOpenLimits) -> Result<Self> {
        limits.validate()?;
        let root = path.as_ref().canonicalize()?;
        let db = backend::database(
            &root.join("control.r818db"),
            limits.each(),
            limits.control_file_bytes,
            false,
        )?;
        let (config, layout) = {
            let tx = db.begin_read()?;
            let t = tx.open_table(META)?;
            (
                Identity::decode(t.get(0)?.ok_or("missing mutable identity")?.value())?,
                Layout::decode(t.get(3)?.ok_or("missing mutable layout")?.value())?,
            )
        };
        layout.validate(&config, limits.canonical_branches)?;
        let store = Self {
            db,
            config,
            layout,
            root,
            limits,
            pool: Mutex::new(Pool {
                entries: VecDeque::new(),
                peak: 0,
            }),
            gate: Mutex::new(()),
        };
        let (progress, epoch, pending) = store.metadata()?;
        epoch.validate(&store.config, &progress)?;
        if let Some(p) = pending {
            if p.before.encode() != progress.encode() {
                return Err("pending mutable source checkpoint mismatch".into());
            }
        } else {
            if store.lookup(store.config.graph.root)?.is_none() {
                return Err("mutable root representative is missing".into());
            }
            for c in [progress.cursor, epoch.prefix_cursor].into_iter().flatten() {
                store.require_cursor(c)?;
            }
        }
        Ok(store)
    }
    fn metadata(&self) -> Result<(Progress, Epoch, Option<Pending>)> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(META)?;
        let p = Progress::decode(t.get(1)?.ok_or("missing mutable checkpoint")?.value())?;
        let epoch = Epoch::read(&t)?;
        let pending = t.get(4)?.map(|v| Pending::decode(v.value())).transpose()?;
        let receipt = t.get(6)?;
        if receipt.is_some() != pending.as_ref().is_some_and(|p| p.receipt.is_some()) {
            return Err("mutable receipt link and redo checkpoint disagree".into());
        }
        if let (Some(p), Some(b)) = (pending.as_ref(), receipt) {
            jobs::ReceiptStep::decode(&self.layout, p, b.value())?;
        }
        Ok((p, epoch, pending))
    }
    fn part_stats(&self, p: Part) -> Result<Option<Stats>> {
        let tx = self.db.begin_read()?;
        let table = tx.open_table(PARTS)?;
        table
            .get(p.as_slice())?
            .map(|v| Stats::decode(v.value()))
            .transpose()
    }
    fn require_clean(&self) -> Result<Progress> {
        let (p, e, pending) = self.metadata()?;
        e.validate(&self.config, &p)?;
        if pending.is_some() {
            return Err("mutable batch is pending; resume its journal before exact reads".into());
        }
        Ok(p)
    }
    pub fn board_size(&self) -> BoardSize {
        self.config.size
    }
    pub fn root_graph(&self) -> Graph {
        self.config
            .graph
            .input
            .graph()
            .expect("validated mutable root")
    }
    pub fn normalization(&self) -> Normalization {
        self.config.graph.normalization
    }
    pub fn labeling_limit(&self) -> u64 {
        self.config.graph.branches
    }
    pub fn hash_bits(&self) -> u8 {
        self.config.hash_bits
    }
    pub fn partition_bits(&self) -> u8 {
        self.layout.bits
    }
    pub fn root_drawn(&self) -> u64 {
        self.config.drawn
    }
    pub fn raise_labeling_limit(&mut self, branches: u64) -> Result<()> {
        self.require_clean()?;
        if branches < self.config.graph.branches {
            return Err("cannot lower mutable labeling budget".into());
        }
        let mut c = self.config.clone();
        c.graph.branches = branches;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        {
            tx.open_table(META)?.insert(0, c.encode().as_slice())?;
        }
        tx.commit()?;
        self.config = c;
        Ok(())
    }
    pub fn status(&self) -> Result<MutableStatus> {
        let (p, e, pending) = self.metadata()?;
        e.validate(&self.config, &p)?;
        let tx = self.db.begin_read()?;
        let parts = tx.open_table(PARTS)?;
        let shards = parts.len()?;
        let pool = self.pool.lock().map_err(|_| "mutable cache poisoned")?;
        let peak = pool.peak;
        drop(pool);
        let value = if p.phase == Phase::Complete && pending.is_none() {
            Some(
                self.probe(self.root_graph())?
                    .ok_or("complete mutable store lacks root")?
                    .value,
            )
        } else {
            None
        };
        let bound = if p.phase == Phase::Census
            || pending.is_some()
            || p.phase == Phase::Solve && p.cursor.is_none()
        {
            None
        } else if p.phase == Phase::Solve {
            Some(
                self.next(&p)?
                    .map_or(self.config.graph.root.graph()?.edge_count(), |r| {
                        r.bucket[0].saturating_sub(1)
                    }),
            )
        } else {
            Some(self.config.graph.root.graph()?.edge_count())
        };
        Ok(MutableStatus {
            source: Status {
                solve_epoch: e.number,
                recomputing: e.active,
                reused_verified_prefix: e.prefix_count,
                phase: p.phase,
                states: p.states,
                expanded: p.expanded,
                solved: p.solved,
                verified: p.verified,
                transitions: p.transitions,
                root_future_margin: value,
                normalization: self.normalization(),
                cache_bytes: self.limits.each() * (self.limits.open_shards + 1),
                file_bytes: self.root.join("control.r818db").metadata()?.len(),
                solved_prefix_edges: bound,
            },
            partition_bits: self.layout.bits,
            shards,
            pending: pending.is_some(),
            pending_targets: pending.as_ref().map_or(0, |p| p.targets),
            pending_writes: pending.as_ref().map_or(0, |p| p.writes),
            journal_bytes: pending.as_ref().map_or(0, |p| p.bytes),
            max_open_shards: self.limits.open_shards,
            peak_open_shards: peak,
            shard_file_cap: self.limits.shard_file_bytes,
            max_record_bytes: (0..=self.config.size.edge_count())
                .map(|e| self.layout.key_width(e))
                .max()
                .unwrap_or(0)
                + 1,
        })
    }
}
