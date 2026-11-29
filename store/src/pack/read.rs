use super::{codec::*, write::PackReport};
use crate::{
    Result, WorkLimits,
    format::{Config, decode_key, key},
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
    mem::size_of,
    path::Path,
    sync::Mutex,
    time::Instant,
};

#[derive(Clone, Copy, Debug)]
pub struct PackOpenLimits {
    pub cache_bytes: usize,
    pub canonical_branches: u64,
}
impl Default for PackOpenLimits {
    fn default() -> Self {
        Self {
            cache_bytes: 16 << 20,
            canonical_branches: 256,
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct CacheStats {
    pub block_hits: u64,
    pub block_reads: u64,
    pub index_page_hits: u64,
    pub index_page_reads: u64,
    pub index_entry_hits: u64,
    pub index_entry_evictions: u64,
    pub block_evictions: u64,
    pub index_page_evictions: u64,
    pub bytes_read: u64,
    pub cached_payload_bytes: usize,
}
#[derive(Clone, Debug)]
pub struct PackInfo {
    pub states: u64,
    pub blocks: u64,
    pub file_bytes: u64,
    pub block_entries: u32,
    pub cache_bytes: usize,
    pub normalization: Normalization,
    pub root_future_margin: Option<i16>,
    pub max_coins: u8,
    pub max_edges: u8,
    pub source_root_covered: bool,
}

struct Cached<T> {
    value: T,
    age: u64,
}
// A block's disk order is the full graph order used by the outer index. Its
// cached keys can be sorted by compact bytes instead: membership is still exact,
// and small graphs no longer consume 49 bytes each in the decoded cache.
struct CompactBlock {
    keys: Vec<u8>,
    values: Vec<i8>,
    stride: usize,
}
fn compact_length(n: u8) -> usize {
    let n = usize::from(n);
    1 + (3 * n + n * n.saturating_sub(1) / 2).div_ceil(8)
}
impl CompactBlock {
    fn new(records: Vec<Record>) -> Result<Self> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(records.len())?;
        for record in records {
            entries.push((decode_key(&record.key)?.compact(), record.value));
        }
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let stride = entries
            .iter()
            .map(|(k, _)| k.len())
            .max()
            .ok_or("empty graph-pack cache block")?;
        let mut keys = vec![0; stride * entries.len()];
        let mut values = Vec::new();
        values.try_reserve_exact(entries.len())?;
        for (i, (key, value)) in entries.into_iter().enumerate() {
            keys[i * stride..i * stride + key.len()].copy_from_slice(&key);
            values.push(value);
        }
        Ok(Self {
            keys,
            values,
            stride,
        })
    }
    fn bytes(&self) -> usize {
        self.keys.capacity() + self.values.capacity()
    }
    fn find(&self, key: &[u8]) -> Option<i8> {
        if key.len() > self.stride {
            return None;
        }
        let mut low = 0;
        let mut high = self.values.len();
        while low < high {
            let middle = low + (high - low) / 2;
            let offset = middle * self.stride;
            let length = compact_length(self.keys[offset]);
            match self.keys[offset..offset + length].cmp(key) {
                std::cmp::Ordering::Equal => return Some(self.values[middle]),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        None
    }
}
pub(super) struct Reader {
    file: Option<File>,
    pub(super) header: Header,
    pages: HashMap<u64, Cached<Vec<u8>>>,
    entries: HashMap<u64, Cached<Index>>,
    blocks: HashMap<u64, Cached<CompactBlock>>,
    page_bytes: usize,
    entry_bytes: usize,
    block_bytes: usize,
    page_budget: usize,
    entry_budget: usize,
    block_budget: usize,
    age: u64,
    stats: CacheStats,
}
impl Reader {
    pub(super) fn open(path: &Path, limits: PackOpenLimits, scope: Scope) -> Result<Self> {
        if !(1 << 14..=1 << 30).contains(&limits.cache_bytes) {
            return Err("graph-pack cache must be 16 KiB..1024 MiB".into());
        }
        let mut file = File::open(path)?;
        let actual = file.metadata()?.len();
        if actual < HEADER as u64 {
            return Err("truncated graph-pack header".into());
        }
        let mut encoded = [0; HEADER];
        file.read_exact(&mut encoded)?;
        let header = Header::decode(encoded, actual, limits.canonical_branches)?;
        if header.scope != scope {
            return Err("graph part requires its matching catalog; closed packs and parts cannot be interchanged".into());
        }
        let page_budget = (limits.cache_bytes / 16).max(4096);
        let entry_budget = limits.cache_bytes / 16;
        let block_budget = limits.cache_bytes - page_budget - entry_budget;
        if header.states.min(u64::from(header.block_entries)) as usize
            * (compact_length(header.max_coins) + 1)
            > block_budget
        {
            return Err("graph-pack cache cannot hold one decoded block".into());
        }
        let mut reader = Reader {
            file: Some(file),
            header: header.clone(),
            pages: HashMap::new(),
            entries: HashMap::new(),
            blocks: HashMap::new(),
            page_bytes: 0,
            entry_bytes: 0,
            block_bytes: 0,
            page_budget,
            entry_budget,
            block_budget,
            age: 0,
            stats: CacheStats::default(),
        };
        if reader.index(0)?.offset != HEADER as u64 {
            return Err("graph-pack first block has the wrong offset".into());
        }
        let last = reader.index(header.blocks - 1)?;
        if last.offset + u64::from(last.bytes) != header.index_offset {
            return Err("graph-pack last block does not meet the index".into());
        }
        Ok(reader)
    }

    pub(super) fn is_open(&self) -> bool {
        self.file.is_some()
    }
    pub(super) fn close(&mut self) {
        self.file = None;
    }
    pub(super) fn reopen(&mut self, path: &Path) -> Result<()> {
        let mut file = File::open(path)?;
        let mut encoded = [0; HEADER];
        file.read_exact(&mut encoded)?;
        if encoded != self.header.encode() || file.metadata()?.len() != self.header.file_bytes {
            return Err("graph-pack header or length changed while closed".into());
        }
        self.file = Some(file);
        Ok(())
    }
    fn file(&mut self) -> Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| "graph-pack file is closed".into())
    }

    pub(super) fn snapshot(&self) -> CacheStats {
        CacheStats {
            cached_payload_bytes: self.page_bytes + self.entry_bytes + self.block_bytes,
            ..self.stats
        }
    }
    fn tick(&mut self) -> u64 {
        self.age = self.age.saturating_add(1);
        self.age
    }
    fn page(&mut self, ordinal: u64) -> Result<&[u8]> {
        let age = self.tick();
        if self.pages.contains_key(&ordinal) {
            self.stats.index_page_hits = self.stats.index_page_hits.saturating_add(1);
            self.pages.get_mut(&ordinal).unwrap().age = age;
        } else {
            let offset = ordinal
                .checked_mul(4096)
                .ok_or("graph-pack page offset overflow")?;
            if offset >= self.header.file_bytes {
                return Err("graph-pack page is beyond file".into());
            }
            let bytes = (self.header.file_bytes - offset).min(4096) as usize;
            let mut page = vec![0; bytes];
            let file = self.file()?;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut page)?;
            while self.page_bytes + bytes > self.page_budget {
                let victim = *self
                    .pages
                    .iter()
                    .min_by_key(|(_, p)| p.age)
                    .ok_or("index cache cannot hold one page")?
                    .0;
                self.page_bytes -= self.pages.remove(&victim).unwrap().value.len();
                self.stats.index_page_evictions = self.stats.index_page_evictions.saturating_add(1);
            }
            self.page_bytes += bytes;
            self.pages.insert(ordinal, Cached { value: page, age });
            self.stats.index_page_reads = self.stats.index_page_reads.saturating_add(1);
            self.stats.bytes_read = self.stats.bytes_read.saturating_add(bytes as u64);
        }
        Ok(&self.pages.get(&ordinal).unwrap().value)
    }
    pub(super) fn index(&mut self, ordinal: u64) -> Result<Index> {
        if ordinal >= self.header.blocks {
            return Err("graph-pack index ordinal is out of range".into());
        }
        let age = self.tick();
        if let Some(entry) = self.entries.get_mut(&ordinal) {
            entry.age = age;
            self.stats.index_entry_hits = self.stats.index_entry_hits.saturating_add(1);
            return Ok(entry.value);
        }
        let offset = self.header.index_offset + ordinal * (INDEX as u64);
        let mut encoded = [0; INDEX];
        let mut copied = 0;
        while copied < INDEX {
            let position = offset + copied as u64;
            let page = self.page(position / 4096)?;
            let start = (position % 4096) as usize;
            let count = (page.len() - start).min(INDEX - copied);
            encoded[copied..copied + count].copy_from_slice(&page[start..start + count]);
            copied += count;
        }
        let decoded = Index::decode(encoded, &self.header, ordinal)?;
        while self.entry_bytes + size_of::<Index>() > self.entry_budget {
            let victim = *self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.age)
                .ok_or("graph-pack index cache cannot hold one entry")?
                .0;
            self.entries.remove(&victim);
            self.entry_bytes -= size_of::<Index>();
            self.stats.index_entry_evictions = self.stats.index_entry_evictions.saturating_add(1);
        }
        self.entries.insert(
            ordinal,
            Cached {
                value: decoded,
                age,
            },
        );
        self.entry_bytes += size_of::<Index>();
        Ok(decoded)
    }
    pub(super) fn read_block(&mut self, ordinal: u64, index: Index) -> Result<Vec<Record>> {
        let mut payload = vec![0; index.bytes as usize];
        let file = self.file()?;
        file.seek(SeekFrom::Start(index.offset))?;
        file.read_exact(&mut payload)?;
        self.stats.block_reads = self.stats.block_reads.saturating_add(1);
        self.stats.bytes_read = self.stats.bytes_read.saturating_add(u64::from(index.bytes));
        if index.payload_crc(self.header.identity(), ordinal, &payload) != index.crc {
            return Err("graph-pack block checksum mismatch".into());
        }
        decode_block(&payload, index.first, index.count)
    }
    pub(super) fn lookup(&mut self, graph: GraphKey) -> Result<Option<i8>> {
        let target = key(graph);
        let mut low = 0;
        let mut high = self.header.blocks;
        while low < high {
            let middle = low + (high - low) / 2;
            if self.index(middle)?.first <= target {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == 0 {
            return Ok(None);
        }
        let ordinal = low - 1;
        let age = self.tick();
        if self.blocks.contains_key(&ordinal) {
            self.stats.block_hits = self.stats.block_hits.saturating_add(1);
            self.blocks.get_mut(&ordinal).unwrap().age = age;
        } else {
            let index = self.index(ordinal)?;
            let records = CompactBlock::new(self.read_block(ordinal, index)?)?;
            let bytes = records.bytes();
            while self.block_bytes + bytes > self.block_budget {
                let victim = *self
                    .blocks
                    .iter()
                    .min_by_key(|(_, b)| b.age)
                    .ok_or("graph-pack cache cannot hold one block")?
                    .0;
                self.block_bytes -= self.blocks.remove(&victim).unwrap().value.bytes();
                self.stats.block_evictions = self.stats.block_evictions.saturating_add(1);
            }
            self.block_bytes += bytes;
            self.blocks.insert(
                ordinal,
                Cached {
                    value: records,
                    age,
                },
            );
        }
        let records = &self.blocks.get(&ordinal).unwrap().value;
        Ok(records.find(&graph.compact()))
    }
    // The outer shard cache can retain verified data after closing a file.
    // The outer Option distinguishes an exact cached miss from required I/O.
    pub(super) fn cached_lookup(&mut self, graph: GraphKey) -> Option<Option<i8>> {
        let target = key(graph);
        let age = self.tick();
        let mut low = 0;
        let mut high = self.header.blocks;
        while low < high {
            let middle = low + (high - low) / 2;
            let entry = self.entries.get_mut(&middle)?;
            entry.age = age;
            self.stats.index_entry_hits = self.stats.index_entry_hits.saturating_add(1);
            if entry.value.first <= target {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == 0 {
            return Some(None);
        }
        let block = self.blocks.get_mut(&(low - 1))?;
        block.age = age;
        self.stats.block_hits = self.stats.block_hits.saturating_add(1);
        Some(block.value.find(&graph.compact()))
    }
    pub(super) fn clear(&mut self) {
        self.pages.clear();
        self.entries.clear();
        self.blocks.clear();
        self.page_bytes = 0;
        self.entry_bytes = 0;
        self.block_bytes = 0;
    }
}

/// Read-only exact data. Opening does not scan the full index or retain all
/// keys. Each process can open the same file with its own bounded caches.
pub struct Pack {
    header: Header,
    reader: Mutex<Reader>,
    cache_bytes: usize,
}
impl Pack {
    pub fn open(path: impl AsRef<Path>, limits: PackOpenLimits) -> Result<Self> {
        let reader = Reader::open(path.as_ref(), limits, Scope::Closed)?;
        let header = reader.header.clone();
        let pack = Self {
            header,
            reader: Mutex::new(reader),
            cache_bytes: limits.cache_bytes,
        };
        pack.probe(pack.header.probe_root.graph()?)?
            .ok_or("graph pack does not cover its verification root")?;
        if pack.header.source_root_covered {
            pack.probe(pack.root_graph())?
                .ok_or("graph pack does not cover its source root")?;
        }
        Ok(pack)
    }
    pub fn root_graph(&self) -> Graph {
        self.header.config.input.graph().expect("validated root")
    }
    pub fn info(&self) -> Result<PackInfo> {
        Ok(PackInfo {
            states: self.header.states,
            blocks: self.header.blocks,
            file_bytes: self.header.file_bytes,
            block_entries: self.header.block_entries,
            cache_bytes: self.cache_bytes,
            normalization: self.header.config.normalization,
            root_future_margin: if self.header.source_root_covered {
                Some(
                    self.probe(self.root_graph())?
                        .ok_or("graph pack lost its source root")?
                        .value,
                )
            } else {
                None
            },
            max_coins: self.header.max_coins,
            max_edges: self.header.max_edges,
            source_root_covered: self.header.source_root_covered,
        })
    }
    pub fn cache_stats(&self) -> Result<CacheStats> {
        let reader = self
            .reader
            .lock()
            .map_err(|_| "graph-pack cache lock poisoned")?;
        Ok(CacheStats {
            cached_payload_bytes: reader.page_bytes + reader.entry_bytes + reader.block_bytes,
            ..reader.stats
        })
    }
    pub fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>> {
        let config = &self.header.config;
        if graph.edge_count() > self.max_probe_edges()
            || ((graph.coins() > self.header.max_coins
                || graph.edge_count() > self.header.max_edges)
                && (config.normalization == Normalization::None
                    || shark_engine::topology::capture::forced_move(graph).is_none()))
        {
            return Ok(None);
        }
        let core = config.normalization.apply(graph, config.branches);
        if !core.complete {
            return Ok(None);
        }
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| "graph-pack cache lock poisoned")?;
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
        let derived = evaluate(
            config,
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
        .ok_or("graph-pack probe exceeded its labeling budget")?;
        let best = if core.first.is_some() {
            core.first
        } else {
            derived.best.and_then(|a| core.map_action(a))
        };
        if graph.coins() != 0 && best.is_none() {
            return Err("graph-pack action mapping failed".into());
        }
        Ok(Some(GraphProbe {
            value: i16::from(value) + i16::from(core.captures),
            best,
            canonical_key: core.key,
            prefix_captures: core.captures,
        }))
    }
    pub fn verify(&self, limits: WorkLimits) -> Result<PackReport> {
        if self.header.states > limits.states || self.header.states > limits.work {
            return Err("graph-pack verification exceeds its state/work budget".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&limits);
        let mut reader = self
            .reader
            .lock()
            .map_err(|_| "graph-pack cache lock poisoned")?;
        reader.clear();
        if reader.file()?.metadata()?.len() != self.header.file_bytes {
            return Err("graph-pack length changed".into());
        }
        let mut previous = None;
        let mut offset = HEADER as u64;
        let mut checked = 0;
        let mut max_coins = 0;
        let mut max_edges = 0;
        let mut source_root_covered = false;
        for ordinal in 0..self.header.blocks {
            if !control.check() {
                return Err(format!(
                    "graph-pack verification stopped: {}",
                    control.stopped.unwrap()
                )
                .into());
            }
            let index = reader.index(ordinal)?;
            if index.offset != offset {
                return Err("graph-pack data blocks are not contiguous".into());
            }
            let records = reader.read_block(ordinal, index)?;
            for record in records {
                if !control.graph() {
                    return Err(format!(
                        "graph-pack verification stopped: {}",
                        control.stopped.unwrap()
                    )
                    .into());
                }
                if previous.is_some_and(|p| p >= record.key) {
                    return Err("graph-pack global key order is invalid".into());
                }
                let graph = decode_key(&record.key)?;
                let shape = graph.graph()?;
                max_coins = max_coins.max(shape.coins());
                max_edges = max_edges.max(shape.edge_count());
                source_root_covered |= graph == self.header.config.root;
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
                    &mut control,
                )?
                .ok_or_else(|| {
                    format!(
                        "graph-pack verification stopped: {}",
                        control.stopped.unwrap()
                    )
                })?;
                checked += 1;
                previous = Some(record.key);
            }
            offset += u64::from(index.bytes);
        }
        if checked != self.header.states
            || offset != self.header.index_offset
            || max_coins != self.header.max_coins
            || max_edges != self.header.max_edges
            || source_root_covered != self.header.source_root_covered
            || previous != Some(key(self.header.probe_root))
        {
            return Err("graph-pack coverage/length mismatch".into());
        }
        Ok(PackReport {
            states: checked,
            blocks: self.header.blocks,
            file_bytes: self.header.file_bytes,
            transitions: control.transitions,
            elapsed: started.elapsed(),
            max_coins,
            max_edges,
            source_root_covered,
        })
    }
}
pub(crate) fn normal_form(config: &Config, graph: shark_engine::topology::GraphKey) -> Result<()> {
    let core = config.normalization.apply(graph.graph()?, config.branches);
    if !core.complete {
        return Err("graph-pack normal form exceeded its labeling budget".into());
    }
    if core.captures != 0 || core.key != graph {
        return Err("graph-pack key is not a canonical normal form".into());
    }
    Ok(())
}
impl ExactGraphSource for Pack {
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
            .map_err(|e| Error::new(format!("graph pack: {e}")))
    }
}
