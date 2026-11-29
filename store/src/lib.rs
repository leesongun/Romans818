//! Transactional disk graph frontiers, exact values, and resumable verification.
//! The rules/search library remains independent of the storage implementation.
mod format;
pub mod pack;
pub mod positions;
mod solve;
mod source;
pub use format::*;
pub use positions::PositionStore;
pub use positions::mutable::{
    MutableBundleIngestReport, MutableJobIngestReport, MutableLimits, MutableOpenLimits,
    MutableReport, MutableStatus, ShardedPositionStore,
};
pub use solve::{Report, Stop, WorkLimits};

use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use shark_engine::topology::{Graph, capture::Normalization};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(crate) const STATES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("r818_graph_states_v1");
pub(crate) const META: TableDefinition<u8, &[u8]> = TableDefinition::new("r818_graph_meta_v1");

/// One exclusive database handle. redb transactions publish graph discoveries,
/// values, and the corresponding restart cursor in the same durable commit.
pub struct Store {
    pub(crate) db: Arc<Database>,
    pub(crate) config: Config,
    path: PathBuf,
    cache_bytes: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct OpenLimits {
    pub cache_bytes: usize,
    pub canonical_branches: u64,
}
impl Default for OpenLimits {
    fn default() -> Self {
        Self {
            cache_bytes: 16 << 20,
            canonical_branches: 256,
        }
    }
}

impl Store {
    pub fn root_graph(&self) -> Graph {
        self.config
            .input
            .graph()
            .expect("validated graph-store root")
    }
    pub fn normalization(&self) -> Normalization {
        self.config.normalization
    }
    pub fn labeling_limit(&self) -> u64 {
        self.config.branches
    }
    /// Raising the work allowance cannot change a fully canonical normal form.
    /// Every persisted graph was fully labeled; no approximate keys are reused.
    pub fn raise_labeling_limit(&mut self, branches: u64) -> Result<()> {
        if branches < self.config.branches {
            return Err("cannot lower a graph store's labeling budget".into());
        }
        if branches == self.config.branches {
            return Ok(());
        }
        let mut next = self.config.clone();
        next.branches = branches;
        let transaction = self.db.begin_write()?;
        {
            let mut metadata = transaction.open_table(META)?;
            metadata.insert(0, next.encode().as_slice())?;
        }
        transaction.commit()?;
        self.config = next;
        Ok(())
    }
    pub fn matches_root(&self, graph: Graph) -> bool {
        let canonical = graph.canonicalize(self.config.branches);
        canonical.complete && canonical.key == self.config.input
    }
    fn builder(limits: OpenLimits) -> Result<redb::Builder> {
        if !(1 << 20..=1 << 30).contains(&limits.cache_bytes) {
            return Err("graph-store cache must be between 1 and 1024 MiB".into());
        }
        let mut builder = Database::builder();
        builder
            .set_cache_size(limits.cache_bytes)
            .create_with_file_format_v3(true);
        Ok(builder)
    }
    pub fn create(
        path: impl AsRef<Path>,
        root: Graph,
        normalization: Normalization,
        limits: OpenLimits,
    ) -> Result<Self> {
        let path = path.as_ref();
        let config = Config::new(root, normalization, limits.canonical_branches)?;
        let db = Arc::new(Self::builder(limits)?.create(path)?);
        let initialized = {
            let transaction = db.begin_read()?;
            transaction.list_tables()?.next().is_some()
        };
        if !initialized {
            let transaction = db.begin_write()?;
            {
                let mut metadata = transaction.open_table(META)?;
                if metadata.get(0)?.is_some() {
                    return Err("graph-store initialization race".into());
                }
                metadata.insert(0, config.encode().as_slice())?;
                metadata.insert(1, Progress::new().encode().as_slice())?;
                let mut states = transaction.open_table(STATES)?;
                states.insert(key(config.root).as_slice(), UNSOLVED.as_slice())?;
            }
            transaction.commit()?;
        }
        let store = Self {
            db,
            config,
            path: path.into(),
            cache_bytes: limits.cache_bytes,
        };
        let (found, _) = store.read_metadata()?;
        if found != store.config {
            return Err(
                "graph-store root, policy, or labeling budget disagrees with existing database"
                    .into(),
            );
        }
        store.validate(limits)?;
        Ok(store)
    }
    pub fn open(path: impl AsRef<Path>, limits: OpenLimits) -> Result<Self> {
        let path = path.as_ref();
        let db = Arc::new(Self::builder(limits)?.open(path)?);
        let config = {
            let transaction = db.begin_read()?;
            let metadata = transaction.open_table(META)?;
            Config::decode(
                metadata
                    .get(0)?
                    .ok_or("missing graph-store identity")?
                    .value(),
            )?
        };
        let store = Self {
            db,
            config,
            path: path.into(),
            cache_bytes: limits.cache_bytes,
        };
        store.validate(limits)?;
        Ok(store)
    }
    fn read_metadata(&self) -> Result<(Config, Progress)> {
        let transaction = self.db.begin_read()?;
        let metadata = transaction.open_table(META)?;
        let config = Config::decode(
            metadata
                .get(0)?
                .ok_or("missing graph-store identity")?
                .value(),
        )?;
        let progress = Progress::decode(
            metadata
                .get(1)?
                .ok_or("missing graph-store checkpoint")?
                .value(),
        )?;
        Ok((config, progress))
    }
    fn validate(&self, limits: OpenLimits) -> Result<()> {
        if self.config.branches > limits.canonical_branches {
            return Err("graph store requires a larger labeling budget".into());
        }
        let normalized = self
            .config
            .normalization
            .apply(self.config.input.graph()?, self.config.branches);
        if !normalized.complete
            || normalized.key != self.config.root
            || normalized.captures != self.config.captures
        {
            return Err("graph-store normalized root is inconsistent".into());
        }
        let (_, p) = self.read_metadata()?;
        let transaction = self.db.begin_read()?;
        let states = transaction.open_table(STATES)?;
        if states.len()? != p.states || states.get(key(self.config.root).as_slice())?.is_none() {
            return Err("graph-store checkpoint disagrees with stored states".into());
        }
        if let Some(cursor) = p.cursor {
            decode_key(&cursor)?;
            if states.get(cursor.as_slice())?.is_none() {
                return Err("graph-store checkpoint cursor is missing".into());
            }
        }
        Ok(())
    }
    pub fn status(&self) -> Result<Status> {
        let (_, p) = self.read_metadata()?;
        let solved_prefix_edges = match p.phase {
            Phase::Census => None,
            Phase::Verify | Phase::Complete => Some(self.config.root.graph()?.edge_count()),
            Phase::Solve => {
                if let Some(cursor) = p.cursor {
                    let transaction = self.db.begin_read()?;
                    let states = transaction.open_table(STATES)?;
                    let next = states
                        .range::<&[u8]>((
                            std::ops::Bound::Excluded(cursor.as_slice()),
                            std::ops::Bound::Unbounded,
                        ))?
                        .next()
                        .transpose()?;
                    Some(
                        next.map(|(k, _)| k.value()[0].saturating_sub(1))
                            .unwrap_or(self.config.root.graph()?.edge_count()),
                    )
                } else {
                    None
                }
            }
        };
        let root_future_margin = if p.phase == Phase::Complete {
            Some(
                self.probe(self.root_graph())?
                    .ok_or("completed graph store does not cover its root")?
                    .value,
            )
        } else {
            None
        };
        Ok(Status {
            solve_epoch: 0,
            recomputing: false,
            reused_verified_prefix: 0,
            phase: p.phase,
            states: p.states,
            expanded: p.expanded,
            solved: p.solved,
            verified: p.verified,
            transitions: p.transitions,
            root_future_margin,
            normalization: self.config.normalization,
            cache_bytes: self.cache_bytes,
            file_bytes: self.path.metadata()?.len(),
            solved_prefix_edges,
        })
    }
    /// Invalidate the completion certificate before a resumable independent pass.
    /// An incomplete census/solve cannot skip directly to verification.
    pub fn restart_verification(&self) -> Result<()> {
        let transaction = self.db.begin_write()?;
        {
            let mut metadata = transaction.open_table(META)?;
            let mut p = Progress::decode(
                metadata
                    .get(1)?
                    .ok_or("missing graph-store checkpoint")?
                    .value(),
            )?;
            if p.phase != Phase::Complete && p.phase != Phase::Verify {
                return Err("graph store must finish solving before verification".into());
            }
            if p.phase == Phase::Complete {
                p.phase = Phase::Verify;
                p.verified = 0;
                p.cursor = None;
            }
            metadata.insert(1, p.encode().as_slice())?;
        }
        transaction.commit()?;
        Ok(())
    }
}
