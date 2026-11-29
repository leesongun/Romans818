//! Compact mutable graph index. Physical representatives are lossless keys;
//! CRC64 is only a bucket selector and collisions are checked by full labeling.
mod export;
mod format;
mod index;
pub mod jobs;
pub mod mutable;
mod recovery;
mod shards;
mod solve;
mod source;
pub use export::{PositionExportOptions, PositionPackReport};

use crate::{
    OpenLimits, Phase, Result, Status, Store,
    format::{Config, Progress},
};
use format::*;
use recovery::Epoch;
use redb::{
    Database, MultimapTableDefinition, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use shark_engine::{
    BoardSize,
    topology::{Graph, GraphKey, capture::Normalization},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const STATES: MultimapTableDefinition<&[u8], &[u8]> =
    MultimapTableDefinition::new("r818_position_states_v1");
const META: TableDefinition<u8, &[u8]> = TableDefinition::new("r818_position_meta_v1");

/// An exclusive, transactional solver index retaining a physical embedding of
/// each canonical graph. Scores/actions remain independent of the embedding.
pub struct PositionStore {
    publication: Mutex<()>,
    db: Arc<Database>,
    config: Identity,
    path: PathBuf,
    cache_bytes: usize,
}
impl PositionStore {
    pub fn create(
        path: impl AsRef<Path>,
        size: BoardSize,
        drawn: u64,
        normalization: Normalization,
        limits: OpenLimits,
    ) -> Result<Self> {
        Self::create_with_hash_bits(path, size, drawn, normalization, limits, 64)
    }
    /// Smaller hashes deliberately force collisions for validation. Even zero
    /// bits retain exact identity; performance then degrades to bucket scans.
    pub fn create_with_hash_bits(
        path: impl AsRef<Path>,
        size: BoardSize,
        drawn: u64,
        normalization: Normalization,
        limits: OpenLimits,
        hash_bits: u8,
    ) -> Result<Self> {
        if hash_bits > 64 {
            return Err("position-store hash width exceeds 64 bits".into());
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
        let physical = Graph::from_drawn(size, core_drawn)?.canonicalize(config.graph.branches);
        if !physical.complete || physical.key != config.graph.root {
            return Err("position-store root representative exceeded its labeling budget".into());
        }
        let path = path.as_ref();
        let db = Arc::new(Store::builder(limits)?.create(path)?);
        let initialized = {
            let transaction = db.begin_read()?;
            transaction.list_tables()?.next().is_some()
                || transaction.list_multimap_tables()?.next().is_some()
        };
        if !initialized {
            let transaction = db.begin_write()?;
            {
                let mut metadata = transaction.open_table(META)?;
                metadata.insert(0, config.encode().as_slice())?;
                metadata.insert(1, Progress::new().encode().as_slice())?;
                let mut states = transaction.open_multimap_table(STATES)?;
                states.insert(
                    config.bucket(config.graph.root).as_slice(),
                    config.encode_row(core_drawn, None)?.as_slice(),
                )?;
            }
            transaction.commit()?;
        }
        let mut store = Self {
            publication: Mutex::new(()),
            db,
            config,
            path: path.into(),
            cache_bytes: limits.cache_bytes,
        };
        let (found, _) = store.read_metadata()?;
        store.config.version = found.version;
        if found != store.config {
            return Err("position-store identity disagrees with existing database".into());
        }
        store.validate(limits)?;
        Ok(store)
    }
    pub fn open(path: impl AsRef<Path>, limits: OpenLimits) -> Result<Self> {
        let path = path.as_ref();
        let db = Arc::new(Store::builder(limits)?.open(path)?);
        let config = {
            let transaction = db.begin_read()?;
            let metadata = transaction.open_table(META)?;
            Identity::decode(
                metadata
                    .get(0)?
                    .ok_or("missing position-store identity")?
                    .value(),
            )?
        };
        let store = Self {
            publication: Mutex::new(()),
            db,
            config,
            path: path.into(),
            cache_bytes: limits.cache_bytes,
        };
        store.validate(limits)?;
        Ok(store)
    }
    fn read_metadata(&self) -> Result<(Identity, Progress)> {
        let transaction = self.db.begin_read()?;
        let metadata = transaction.open_table(META)?;
        Ok((
            Identity::decode(
                metadata
                    .get(0)?
                    .ok_or("missing position-store identity")?
                    .value(),
            )?,
            Progress::decode(
                metadata
                    .get(1)?
                    .ok_or("missing position-store checkpoint")?
                    .value(),
            )?,
        ))
    }
    fn validate(&self, limits: OpenLimits) -> Result<()> {
        let c = &self.config;
        c.validate(limits.canonical_branches)?;
        let (_, p) = self.read_metadata()?;
        let transaction = self.db.begin_read()?;
        let states = transaction.open_multimap_table(STATES)?;
        let meta = transaction.open_table(META)?;
        let epoch = Epoch::read(&meta)?;
        epoch.validate(c, &p)?;
        if states.len()? != p.states || index::lookup(&states, c, c.graph.root)?.is_none() {
            return Err("position-store checkpoint disagrees with stored states".into());
        }
        for saved in [p.cursor, epoch.prefix_cursor].into_iter().flatten() {
            let (bucket, rank) = cursor(&saved)?;
            let mut found = 0;
            for value in states.get(bucket.as_slice())? {
                let value = value?;
                if c.rank(bucket, value.value())? == rank {
                    c.decode_row(bucket, value.value())?;
                    found += 1;
                }
            }
            if found != 1 {
                return Err("position-store checkpoint cursor is missing or duplicated".into());
            }
        }
        Ok(())
    }
    pub fn format_version(&self) -> u8 {
        self.config.version
    }
    pub fn root_graph(&self) -> Graph {
        self.config.graph.input.graph().expect("validated root")
    }
    pub fn board_size(&self) -> BoardSize {
        self.config.size
    }
    pub fn root_drawn(&self) -> u64 {
        self.config.drawn
    }
    pub fn hash_bits(&self) -> u8 {
        self.config.hash_bits
    }
    pub fn normalization(&self) -> Normalization {
        self.config.graph.normalization
    }
    pub fn labeling_limit(&self) -> u64 {
        self.config.graph.branches
    }
    pub fn matches_root(&self, graph: Graph) -> bool {
        let canonical = graph.canonicalize(self.labeling_limit());
        canonical.complete && canonical.key == self.config.graph.input
    }
    pub fn raise_labeling_limit(&mut self, branches: u64) -> Result<()> {
        if branches < self.labeling_limit() {
            return Err("cannot lower a position store's labeling budget".into());
        }
        let mut config = self.config.clone();
        config.graph.branches = branches;
        let transaction = self.db.begin_write()?;
        {
            transaction
                .open_table(META)?
                .insert(0, config.encode().as_slice())?;
        }
        transaction.commit()?;
        self.config = config;
        Ok(())
    }
    pub fn status(&self) -> Result<Status> {
        let tx = self.db.begin_read()?;
        let meta = tx.open_table(META)?;
        let p = Progress::decode(meta.get(1)?.ok_or("missing position checkpoint")?.value())?;
        let epoch = Epoch::read(&meta)?;
        epoch.validate(&self.config, &p)?;
        let states = tx.open_multimap_table(STATES)?;
        let solved_prefix_edges = Epoch::fresh_bound(&self.config, &p, &states)?;
        let root_future_margin = if p.phase == Phase::Complete {
            Some(
                self.probe(self.root_graph())?
                    .ok_or("completed position store does not cover its root")?
                    .value,
            )
        } else {
            None
        };
        Ok(Status {
            solve_epoch: epoch.number,
            recomputing: epoch.active,
            reused_verified_prefix: epoch.prefix_count,
            phase: p.phase,
            states: p.states,
            expanded: p.expanded,
            solved: p.solved,
            verified: p.verified,
            transitions: p.transitions,
            root_future_margin,
            normalization: self.normalization(),
            cache_bytes: self.cache_bytes,
            file_bytes: self.path.metadata()?.len(),
            solved_prefix_edges,
        })
    }
    pub fn restart_verification(&self) -> Result<()> {
        let transaction = self.db.begin_write()?;
        {
            let mut metadata = transaction.open_table(META)?;
            let mut p = Progress::decode(
                metadata
                    .get(1)?
                    .ok_or("missing position-store checkpoint")?
                    .value(),
            )?;
            let mut epoch = Epoch::read(&metadata)?;
            epoch.validate(&self.config, &p)?;
            if ![Phase::Verify, Phase::Complete].contains(&p.phase) {
                return Err("position store must finish solving before verification".into());
            }
            if p.phase == Phase::Complete {
                p.phase = Phase::Verify;
                p.verified = 0;
                p.cursor = None;
                epoch.prefix_count = 0;
                epoch.prefix_cursor = None;
            }
            metadata.insert(1, p.encode().as_slice())?;
            epoch.store(&mut metadata)?;
        }
        transaction.commit()?;
        Ok(())
    }
}
