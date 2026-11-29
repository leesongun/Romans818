use super::{codec::*, *};
use crate::{
    WorkLimits,
    format::{decode_key, key},
    pack::{CacheStats, PackOpenLimits, Scope, normal_form, read::Reader},
    solve::{Control, evaluate},
};
use shark_engine::{
    Error,
    topology::{
        Graph, GraphKey,
        capture::Normalization,
        census::{ExactGraphSource, GraphProbe, ReducedValue},
    },
};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct ShardOpenLimits {
    pub cache_bytes: usize,
    pub canonical_branches: u64,
    pub open_parts: usize,
}
impl Default for ShardOpenLimits {
    fn default() -> Self {
        Self {
            cache_bytes: 16 << 20,
            canonical_branches: 256,
            open_parts: 8,
        }
    }
}
#[derive(Clone, Debug)]
pub struct ShardInfo {
    pub catalog_version: u8,
    pub states: u64,
    pub parts: u64,
    pub file_bytes: u64,
    pub catalog_bytes: u64,
    pub partition_bits: u8,
    pub hash_bits: u8,
    pub cache_bytes: usize,
    pub open_parts: usize,
    pub max_coins: u8,
    pub max_edges: u8,
    pub source_root_covered: bool,
    pub root_future_margin: Option<i16>,
    pub normalization: Normalization,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct ShardCacheStats {
    pub catalog_page_reads: u64,
    pub catalog_page_hits: u64,
    pub catalog_page_evictions: u64,
    pub part_opens: u64,
    pub part_evictions: u64,
    pub part_cache_hits: u64,
    pub part_cache_evictions: u64,
    pub open_parts: usize,
    pub cached_parts: usize,
    pub cached_payload_bytes: usize,
    pub blocks: CacheStats,
}
#[derive(Clone, Debug)]
pub struct ShardVerification {
    pub states: u64,
    pub parts: u64,
    pub blocks: u64,
    pub transitions: u64,
    pub elapsed: Duration,
}
struct Page {
    bytes: Vec<u8>,
    age: u64,
}
struct Part {
    reader: Reader,
    age: u64,
}
struct SetReader {
    file: File,
    header: Catalog,
    base: PathBuf,
    pages: HashMap<u64, Page>,
    parts: HashMap<u64, Part>,
    age: u64,
    page_budget: usize,
    data_budget: usize,
    part_budget: usize,
    max_open: usize,
    branches: u64,
    stats: ShardCacheStats,
    retired: CacheStats,
}
fn add(to: &mut CacheStats, from: CacheStats) {
    to.block_hits = to.block_hits.saturating_add(from.block_hits);
    to.block_reads = to.block_reads.saturating_add(from.block_reads);
    to.index_page_hits = to.index_page_hits.saturating_add(from.index_page_hits);
    to.index_page_reads = to.index_page_reads.saturating_add(from.index_page_reads);
    to.index_entry_hits = to.index_entry_hits.saturating_add(from.index_entry_hits);
    to.index_entry_evictions = to
        .index_entry_evictions
        .saturating_add(from.index_entry_evictions);
    to.block_evictions = to.block_evictions.saturating_add(from.block_evictions);
    to.index_page_evictions = to
        .index_page_evictions
        .saturating_add(from.index_page_evictions);
    to.bytes_read = to.bytes_read.saturating_add(from.bytes_read);
}
impl SetReader {
    fn tick(&mut self) -> u64 {
        self.age = self.age.saturating_add(1);
        self.age
    }
    fn descriptor(&mut self, slot: u64) -> Result<Option<Descriptor>> {
        if slot >= self.header.slots() {
            return Err("catalog slot is outside its range".into());
        }
        let offset = HEADER as u64 + slot * ENTRY;
        let page_id = offset / 4096;
        let age = self.tick();
        if let Some(page) = self.pages.get_mut(&page_id) {
            page.age = age;
            self.stats.catalog_page_hits += 1;
        } else {
            while self.pages.len() * 4096 + 4096 > self.page_budget {
                let victim = *self
                    .pages
                    .iter()
                    .min_by_key(|(_, p)| p.age)
                    .ok_or("catalog cache cannot hold a page")?
                    .0;
                self.pages.remove(&victim);
                self.stats.catalog_page_evictions += 1;
            }
            let length = (self.header.catalog_bytes() - page_id * 4096).min(4096) as usize;
            let mut bytes = vec![0; length];
            self.file.seek(SeekFrom::Start(page_id * 4096))?;
            self.file.read_exact(&mut bytes)?;
            self.pages.insert(page_id, Page { bytes, age });
            self.stats.catalog_page_reads += 1;
        }
        let page = &self.pages[&page_id].bytes;
        let start = (offset % 4096) as usize;
        Descriptor::decode(page[start..start + 64].try_into()?, &self.header, slot)
    }
    fn evict(&mut self, slot: u64) {
        if let Some(part) = self.parts.remove(&slot) {
            add(&mut self.retired, part.reader.snapshot());
            self.stats.part_evictions += u64::from(part.reader.is_open());
            self.stats.part_cache_evictions += 1;
        }
    }
    fn reserve_part(&mut self, slot: u64) -> Result<()> {
        // File handles and decoded data have separate limits. Reserve the
        // target's entire local cache allowance before permitting it to grow.
        // Layout metadata is bounded too, even when many parts are tiny.
        loop {
            let other_bytes = self
                .parts
                .iter()
                .filter(|(id, _)| **id != slot)
                .map(|(_, p)| p.reader.snapshot().cached_payload_bytes)
                .sum::<usize>();
            if other_bytes + self.part_budget <= self.data_budget
                && (self.parts.contains_key(&slot) || self.parts.len() < 256)
            {
                return Ok(());
            }
            let victim = *self
                .parts
                .iter()
                .filter(|(id, _)| **id != slot)
                .min_by_key(|(_, p)| p.age)
                .ok_or("shard cache cannot reserve one part")?
                .0;
            self.evict(victim);
        }
    }
    fn part(&mut self, slot: u64) -> Result<Option<&mut Reader>> {
        let Some(descriptor) = self.descriptor(slot)? else {
            return Ok(None);
        };
        let age = self.tick();
        self.reserve_part(slot)?;
        if !self.parts.get(&slot).is_some_and(|p| p.reader.is_open()) {
            while self.parts.values().filter(|p| p.reader.is_open()).count() >= self.max_open {
                let victim = *self
                    .parts
                    .iter()
                    .filter(|(_, p)| p.reader.is_open())
                    .min_by_key(|(_, p)| p.age)
                    .ok_or("empty part handle cache")?
                    .0;
                self.parts.get_mut(&victim).unwrap().reader.close();
                self.stats.part_evictions += 1;
            }
            let mut scope = self.header.scope(slot)?;
            scope.generation = descriptor.generation;
            let path = part_path(&generation_path(&self.base, scope.generation), scope);
            if let Some(part) = self.parts.get_mut(&slot) {
                part.reader.reopen(&path)?;
            } else {
                let reader = Reader::open(
                    &path,
                    PackOpenLimits {
                        cache_bytes: self.part_budget,
                        canonical_branches: self.branches,
                    },
                    Scope::Part(scope),
                )?;
                let h = &reader.header;
                let encoded = h.encode();
                if h.config != self.header.config
                    || h.states != descriptor.states
                    || h.blocks != descriptor.blocks
                    || h.file_bytes != descriptor.bytes
                    || h.max_coins != descriptor.max_coins
                    || h.max_edges != descriptor.max_edges
                    || h.block_entries != self.header.block_entries
                    || u64::from_le_bytes(encoded[184..192].try_into()?) != descriptor.header_crc
                {
                    return Err("part header disagrees with its catalog descriptor".into());
                }
                self.parts.insert(slot, Part { reader, age });
            }
            self.stats.part_opens += 1;
        }
        let part = self.parts.get_mut(&slot).expect("opened part");
        part.age = age;
        Ok(Some(&mut part.reader))
    }
    fn lookup(&mut self, graph: GraphKey) -> Result<Option<i8>> {
        let Some(slot) = self.header.slot(graph) else {
            return Ok(None);
        };
        let age = self.tick();
        if let Some(part) = self.parts.get_mut(&slot) {
            part.age = age;
            if let Some(value) = part.reader.cached_lookup(graph) {
                self.stats.part_cache_hits += 1;
                return Ok(value);
            }
        }
        self.part(slot)?
            .map(|part| part.lookup(graph))
            .transpose()
            .map(Option::flatten)
    }
    fn snapshot(&self) -> ShardCacheStats {
        let mut blocks = self.retired;
        let mut bytes = self.pages.values().map(|p| p.bytes.len()).sum::<usize>();
        for part in self.parts.values() {
            let stats = part.reader.snapshot();
            bytes += stats.cached_payload_bytes;
            blocks.cached_payload_bytes += stats.cached_payload_bytes;
            add(&mut blocks, stats);
        }
        ShardCacheStats {
            cached_payload_bytes: bytes,
            open_parts: self.parts.values().filter(|p| p.reader.is_open()).count(),
            cached_parts: self.parts.len(),
            blocks,
            ..self.stats
        }
    }
    fn clear(&mut self) {
        let old = std::mem::take(&mut self.parts);
        for (_, part) in old {
            add(&mut self.retired, part.reader.snapshot());
        }
        self.pages.clear();
    }
}

pub struct ShardedPack {
    pub(super) header: Catalog,
    reader: Mutex<SetReader>,
    limits: ShardOpenLimits,
}
impl ShardedPack {
    // Worker recurrence already supplies a fully normalized canonical child.
    // Avoid probing its own children again for each parent action.
    pub(crate) fn worker_source(
        &self,
        config: &crate::format::Config,
        layer: u8,
        reuse_snapshot: bool,
    ) -> Result<()> {
        if &self.header.config != config {
            return Err("worker inputs must match the job configuration".into());
        }
        if !reuse_snapshot && self.header.max_edges >= layer {
            return Err(
                "worker inputs must match the job configuration and contain only lower layers"
                    .into(),
            );
        }
        Ok(())
    }
    pub(crate) fn worker_value(&self, graph: GraphKey) -> Result<Option<i8>> {
        self.reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?
            .lookup(graph)
    }
    pub fn open(path: impl AsRef<Path>, limits: ShardOpenLimits) -> Result<Self> {
        Self::open_at(path.as_ref(), crate::pack::parent(path.as_ref()), limits)
    }
    pub(crate) fn open_at(path: &Path, base: &Path, limits: ShardOpenLimits) -> Result<Self> {
        if !(1 << 20..=1 << 30).contains(&limits.cache_bytes)
            || !(1..=64).contains(&limits.open_parts)
        {
            return Err("shard cache must be 1..1024 MiB and open parts 1..64".into());
        }
        let mut file = File::open(path)?;
        let mut bytes = [0; HEADER];
        file.read_exact(&mut bytes)?;
        let header = Catalog::decode(bytes, file.metadata()?.len(), limits.canonical_branches)?;
        let page_budget = (limits.cache_bytes / 16).max(4096);
        let data_budget = limits.cache_bytes - page_budget;
        let n = usize::from(header.max_coins);
        let compact = 1 + (3 * n + n * n.saturating_sub(1) / 2).div_ceil(8);
        let decoded = header.states.min(u64::from(header.block_entries)) as usize * (compact + 1);
        let part_budget = (data_budget / 16)
            .max(2 * decoded + 8192)
            .max(1 << 14)
            .min(data_budget);
        let base = base.canonicalize()?;
        let reader = SetReader {
            file,
            header: header.clone(),
            base,
            pages: HashMap::new(),
            parts: HashMap::new(),
            age: 0,
            page_budget,
            data_budget,
            part_budget,
            max_open: limits.open_parts,
            branches: limits.canonical_branches,
            stats: ShardCacheStats::default(),
            retired: CacheStats::default(),
        };
        let pack = Self {
            header,
            reader: Mutex::new(reader),
            limits,
        };
        pack.probe(pack.header.anchor.graph()?)?
            .ok_or("shard catalog does not cover its verification anchor")?;
        if pack.header.source_root_covered {
            pack.probe(pack.root_graph())?
                .ok_or("shard catalog does not cover its source root")?;
        }
        Ok(pack)
    }
    pub fn root_graph(&self) -> Graph {
        self.header
            .config
            .input
            .graph()
            .expect("validated source root")
    }
    /// The catalog's own generation. V2 catalogs can also reference older
    /// sibling generations through individual descriptors.
    pub fn generation_directory(&self) -> Result<PathBuf> {
        let reader = self
            .reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?;
        Ok(generation_path(&reader.base, self.header.generation))
    }
    pub(crate) fn is_generation_path(&self, path: &Path) -> Result<bool> {
        let reader = self
            .reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?;
        Ok(path
            .strip_prefix(&reader.base)
            .ok()
            .and_then(|p| p.components().next())
            .is_some_and(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(|s| s.starts_with(".r818-shards-"))
            }))
    }
    pub fn info(&self) -> Result<ShardInfo> {
        Ok(ShardInfo {
            catalog_version: self.header.version,
            states: self.header.states,
            parts: self.header.parts,
            file_bytes: self.header.artifact_bytes,
            catalog_bytes: self.header.catalog_bytes(),
            partition_bits: self.header.bits,
            hash_bits: self.header.hash_bits,
            cache_bytes: self.limits.cache_bytes,
            open_parts: self.limits.open_parts,
            max_coins: self.header.max_coins,
            max_edges: self.header.max_edges,
            source_root_covered: self.header.source_root_covered,
            normalization: self.header.config.normalization,
            root_future_margin: if self.header.source_root_covered {
                Some(
                    self.probe(self.root_graph())?
                        .ok_or("shards lost their source root")?
                        .value,
                )
            } else {
                None
            },
        })
    }
    pub fn cache_stats(&self) -> Result<ShardCacheStats> {
        Ok(self
            .reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?
            .snapshot())
    }
    pub fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>> {
        let c = &self.header.config;
        if graph.edge_count() > self.max_probe_edges()
            || ((graph.coins() > self.header.max_coins
                || graph.edge_count() > self.header.max_edges)
                && (c.normalization == Normalization::None
                    || shark_engine::topology::capture::forced_move(graph).is_none()))
        {
            return Ok(None);
        }
        let core = c.normalization.apply(graph, c.branches);
        if !core.complete {
            return Ok(None);
        }
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?;
        let Some(value) = reader.lookup(core.key)? else {
            return Ok(None);
        };
        let limits = WorkLimits {
            time: None,
            work: u64::MAX,
            transitions: u64::MAX,
            ..WorkLimits::default()
        };
        let mut control = Control::new(&limits);
        let computed = evaluate(
            c,
            core.key,
            |child| {
                Ok(reader.lookup(child)?.map(|v| ReducedValue {
                    value: i16::from(v),
                    best: None,
                }))
            },
            Some(ReducedValue {
                value: i16::from(value),
                best: None,
            }),
            &mut control,
        )?
        .ok_or("sharded probe exceeded its labeling budget")?;
        let best = core
            .first
            .or_else(|| computed.best.and_then(|a| core.map_action(a)));
        if graph.coins() != 0 && best.is_none() {
            return Err("shard graph action mapping failed".into());
        }
        Ok(Some(GraphProbe {
            value: i16::from(value) + i16::from(core.captures),
            best,
            canonical_key: core.key,
            prefix_captures: core.captures,
        }))
    }
    pub fn verify(&self, limits: WorkLimits) -> Result<ShardVerification> {
        if self.header.states > limits.states || self.header.states > limits.work {
            return Err("shard verification exceeds its state/work budget".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&limits);
        self.verify_from(0, &mut control, started)
    }
    pub(super) fn verify_new(
        &self,
        first_layer: u8,
        control: &mut Control<'_>,
    ) -> Result<ShardVerification> {
        self.verify_from(first_layer, control, Instant::now())
    }
    fn verify_from(
        &self,
        first_layer: u8,
        control: &mut Control<'_>,
        started: Instant,
    ) -> Result<ShardVerification> {
        let before = control.transitions;
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| "shard cache lock poisoned")?;
        reader.clear();
        let mut header = [0; HEADER];
        reader.file.seek(SeekFrom::Start(0))?;
        reader.file.read_exact(&mut header)?;
        if header != self.header.encode()
            || reader.file.metadata()?.len() != self.header.catalog_bytes()
        {
            return Err("shard catalog changed".into());
        }
        let mut states = 0u64;
        let mut parts = 0u64;
        let mut blocks = 0u64;
        let mut artifact = self.header.catalog_bytes();
        let mut max_coins = 0;
        let mut max_edges = 0;
        let mut root = false;
        let mut anchor = None;
        for slot in (u64::from(first_layer) << self.header.bits)..self.header.slots() {
            if !control.check() {
                return Err(
                    format!("shard verification stopped: {}", control.stopped.unwrap()).into(),
                );
            }
            let Some(descriptor) = reader.descriptor(slot)? else {
                continue;
            };
            let mut scope = self.header.scope(slot)?;
            scope.generation = descriptor.generation;
            let h = reader.part(slot)?.ok_or("missing shard")?.header.clone();
            let mut previous = None;
            let mut count = 0;
            let mut offset = 256;
            let mut coins = 0;
            for ordinal in 0..h.blocks {
                if !control.check() {
                    return Err("shard verification stopped during block read".into());
                }
                let part = reader.part(slot)?.ok_or("missing shard")?;
                let index = part.index(ordinal)?;
                if index.offset != offset {
                    return Err("shard blocks are not contiguous".into());
                }
                let records = part.read_block(ordinal, index)?;
                for record in records {
                    if !control.graph() {
                        return Err(format!(
                            "shard verification stopped: {}",
                            control.stopped.unwrap()
                        )
                        .into());
                    }
                    let graph = decode_key(&record.key)?;
                    if previous.is_some_and(|p| p >= record.key) || !scope.contains(graph) {
                        return Err("shard key order or partition membership is invalid".into());
                    }
                    normal_form(&self.header.config, graph)?;
                    evaluate(
                        &self.header.config,
                        graph,
                        |child| {
                            Ok(reader.lookup(child)?.map(|v| ReducedValue {
                                value: i16::from(v),
                                best: None,
                            }))
                        },
                        Some(ReducedValue {
                            value: i16::from(record.value),
                            best: None,
                        }),
                        control,
                    )?
                    .ok_or_else(|| {
                        format!("shard verification stopped: {}", control.stopped.unwrap())
                    })?;
                    coins = coins.max(graph.graph()?.coins());
                    root |= graph == self.header.config.root;
                    anchor = greater(anchor, graph);
                    previous = Some(record.key);
                    count += 1;
                }
                offset += u64::from(index.bytes);
            }
            if count != descriptor.states
                || offset != h.index_offset
                || coins != h.max_coins
                || previous != Some(key(h.probe_root))
            {
                return Err("shard record coverage or bounds mismatch".into());
            }
            states = states
                .checked_add(count)
                .ok_or("shard state count overflow")?;
            parts += 1;
            blocks = blocks
                .checked_add(h.blocks)
                .ok_or("shard block count overflow")?;
            artifact = artifact
                .checked_add(h.file_bytes)
                .ok_or("shard artifact count overflow")?;
            max_coins = max_coins.max(coins);
            max_edges = max_edges.max(h.max_edges);
        }
        if first_layer == 0
            && (states != self.header.states
                || parts != self.header.parts
                || artifact != self.header.artifact_bytes
                || max_coins != self.header.max_coins
                || max_edges != self.header.max_edges
                || root != self.header.source_root_covered
                || anchor != Some(self.header.anchor))
        {
            return Err("shard catalog global closure/coverage metadata mismatch".into());
        }
        Ok(ShardVerification {
            states,
            parts,
            blocks,
            transitions: control.transitions - before,
            elapsed: started.elapsed(),
        })
    }
}
impl ExactGraphSource for ShardedPack {
    fn max_probe_edges(&self) -> u8 {
        self.header.max_edges
            + if self.header.config.normalization == Normalization::None {
                0
            } else {
                25
            }
    }
    fn probe(&self, graph: Graph) -> std::result::Result<Option<GraphProbe>, Error> {
        self.probe(graph)
            .map_err(|e| Error::new(format!("sharded graph pack: {e}")))
    }
}
