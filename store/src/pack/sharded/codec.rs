use super::*;
use crate::{
    format::{Config, key},
    pack::codec::{PartScope, partition},
};
use shark_engine::{checksum, topology::GraphKey};
use std::path::{Path, PathBuf};

pub(super) const HEADER: usize = 256;
pub(super) const ENTRY: u64 = 64;

pub(super) fn generation_path(parent: &Path, id: [u8; 16]) -> PathBuf {
    let name = id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    parent.join(format!(".r818-shards-{name}"))
}
pub(super) fn part_path(root: &Path, scope: PartScope) -> PathBuf {
    root.join(format!("{:02x}", scope.layer))
        .join(format!("{:04x}.r818part", scope.prefix))
}
#[derive(Clone)]
pub(super) struct Catalog {
    pub version: u8,
    pub config: Config,
    pub generation: [u8; 16],
    pub states: u64,
    pub parts: u64,
    pub artifact_bytes: u64,
    pub edge_bound: u8,
    pub bits: u8,
    pub hash_bits: u8,
    pub max_coins: u8,
    pub max_edges: u8,
    pub source_root_covered: bool,
    pub anchor: GraphKey,
    pub block_entries: u32,
}
impl Catalog {
    pub fn slots(&self) -> u64 {
        (u64::from(self.edge_bound) + 1) << self.bits
    }
    pub fn catalog_bytes(&self) -> u64 {
        HEADER as u64 + self.slots() * ENTRY
    }
    pub fn scope(&self, slot: u64) -> Result<PartScope> {
        if slot >= self.slots() {
            return Err("shard catalog slot is out of range".into());
        }
        Ok(PartScope {
            generation: self.generation,
            layer: (slot >> self.bits) as u8,
            bits: self.bits,
            hash_bits: self.hash_bits,
            prefix: (slot & ((1 << self.bits) - 1)) as u16,
        })
    }
    pub fn slot(&self, graph: GraphKey) -> Option<u64> {
        let layer = graph.graph().expect("validated graph").edge_count();
        (layer <= self.edge_bound).then(|| {
            (u64::from(layer) << self.bits)
                | u64::from(partition(
                    crate::format::fingerprint(graph),
                    self.hash_bits,
                    self.bits,
                ))
        })
    }
    pub fn identity(&self) -> u64 {
        let identity = checksum::update(
            checksum::update(checksum::update(0, &self.config.encode()), &self.generation),
            &[self.edge_bound, self.bits, self.hash_bits],
        );
        if self.version == 2 {
            checksum::update(identity, b"R818GC02")
        } else {
            identity
        }
    }
    pub fn encode(&self) -> [u8; HEADER] {
        let mut b = [0; HEADER];
        b[..8].copy_from_slice(if self.version == 2 {
            b"R818GC02"
        } else {
            b"R818GC01"
        });
        b[8..12].copy_from_slice(&u32::from(self.version).to_le_bytes());
        b[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
        b[16..136].copy_from_slice(&self.config.encode());
        b[136..152].copy_from_slice(&self.generation);
        b[152..160].copy_from_slice(&self.states.to_le_bytes());
        b[160..168].copy_from_slice(&self.parts.to_le_bytes());
        b[168..176].copy_from_slice(&self.artifact_bytes.to_le_bytes());
        b[176] = self.edge_bound;
        b[177] = self.bits;
        b[178] = self.hash_bits;
        b[179] = self.max_coins;
        b[180] = self.max_edges;
        b[181] = u8::from(self.source_root_covered);
        b[182] = 1;
        for (field, word) in b[192..240].chunks_exact_mut(8).zip(self.anchor.words()) {
            field.copy_from_slice(&word.to_be_bytes());
        }
        b[240..248].copy_from_slice(&self.slots().to_le_bytes());
        b[248..252].copy_from_slice(&self.block_entries.to_le_bytes());
        let crc = checksum::update(0, &b);
        b[184..192].copy_from_slice(&crc.to_le_bytes());
        b
    }
    pub fn decode(mut b: [u8; HEADER], actual: u64, branches: u64) -> Result<Self> {
        let crc = u64::from_le_bytes(b[184..192].try_into()?);
        b[184..192].fill(0);
        let version = match (&b[..8], u32::from_le_bytes(b[8..12].try_into()?)) {
            (b"R818GC01", 1) => 1,
            (b"R818GC02", 2) => 2,
            _ => return Err("invalid shard catalog version".into()),
        };
        if u32::from_le_bytes(b[12..16].try_into()?) != HEADER as u32
            || checksum::update(0, &b) != crc
            || b[176] > 100
            || b[177] > 16
            || b[178] > 64
            || b[177] > b[178]
            || b[179] > 25
            || b[180] > b[176]
            || b[181] > 1
            || b[182] != 1
            || b[183] != 0
            || b[252..].iter().any(|v| *v != 0)
        {
            return Err("invalid shard catalog header, version, or checksum".into());
        }
        let field = |i| u64::from_le_bytes(b[i..i + 8].try_into().expect("fixed catalog field"));
        let catalog = Self {
            version,
            config: Config::decode(&b[16..136])?,
            generation: b[136..152].try_into()?,
            states: field(152),
            parts: field(160),
            artifact_bytes: field(168),
            edge_bound: b[176],
            bits: b[177],
            hash_bits: b[178],
            max_coins: b[179],
            max_edges: b[180],
            source_root_covered: b[181] == 1,
            anchor: GraphKey::from_words(std::array::from_fn(|i| {
                u64::from_be_bytes(
                    b[192 + 8 * i..200 + 8 * i]
                        .try_into()
                        .expect("fixed anchor key"),
                )
            }))?,
            block_entries: u32::from_le_bytes(b[248..252].try_into()?),
        };
        if catalog.config.branches > branches {
            return Err("shard catalog requires a larger labeling budget".into());
        }
        if catalog.states == 0
            || catalog.parts == 0
            || catalog.parts > catalog.slots()
            || catalog.parts > catalog.states
            || field(240) != catalog.slots()
            || actual != catalog.catalog_bytes()
            || catalog.artifact_bytes < actual
            || catalog.block_entries == 0
            || catalog.block_entries > 4096
            || catalog.anchor.graph()?.edge_count() > catalog.max_edges
            || catalog.anchor.graph()?.coins() > catalog.max_coins
            || (catalog.source_root_covered
                && (catalog.config.root.graph()?.edge_count() > catalog.max_edges
                    || catalog.config.root.graph()?.coins() > catalog.max_coins))
        {
            return Err("invalid shard catalog counts, bounds, or length".into());
        }
        let core = catalog
            .config
            .normalization
            .apply(catalog.config.input.graph()?, catalog.config.branches);
        if !core.complete
            || core.key != catalog.config.root
            || core.captures != catalog.config.captures
        {
            return Err("shard catalog source normalization is inconsistent".into());
        }
        crate::pack::normal_form(&catalog.config, catalog.anchor)?;
        Ok(catalog)
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Descriptor {
    pub generation: [u8; 16],
    pub states: u64,
    pub blocks: u64,
    pub bytes: u64,
    pub header_crc: u64,
    pub max_coins: u8,
    pub max_edges: u8,
}
impl Descriptor {
    pub fn encode(self, catalog: &Catalog, slot: u64) -> [u8; 64] {
        let mut b = [0; 64];
        for (field, n) in
            b[..32]
                .chunks_exact_mut(8)
                .zip([self.states, self.blocks, self.bytes, self.header_crc])
        {
            field.copy_from_slice(&n.to_le_bytes());
        }
        b[32] = self.max_coins;
        b[33] = self.max_edges;
        if catalog.version == 2 {
            b[40..56].copy_from_slice(&self.generation);
        }
        let crc = checksum::update(
            checksum::update(catalog.identity(), &slot.to_le_bytes()),
            &b[..56],
        );
        b[56..].copy_from_slice(&crc.to_le_bytes());
        b
    }
    pub fn decode(b: [u8; 64], catalog: &Catalog, slot: u64) -> Result<Option<Self>> {
        if b.iter().all(|v| *v == 0) {
            return Ok(None);
        }
        let field = |i| u64::from_le_bytes(b[i..i + 8].try_into().expect("fixed descriptor field"));
        let descriptor = Self {
            generation: if catalog.version == 2 {
                b[40..56].try_into()?
            } else {
                catalog.generation
            },
            states: field(0),
            blocks: field(8),
            bytes: field(16),
            header_crc: field(24),
            max_coins: b[32],
            max_edges: b[33],
        };
        if checksum::update(
            checksum::update(catalog.identity(), &slot.to_le_bytes()),
            &b[..56],
        ) != field(56)
            || b[34..if catalog.version == 2 { 40 } else { 56 }]
                .iter()
                .any(|v| *v != 0)
            || descriptor.states == 0
            || descriptor.max_coins > catalog.max_coins
            || descriptor.max_edges != catalog.scope(slot)?.layer
            || descriptor.max_edges > catalog.max_edges
            || descriptor.blocks != descriptor.states.div_ceil(u64::from(catalog.block_entries))
            || u128::from(descriptor.bytes)
                < 256 + 4 * u128::from(descriptor.states) + 81 * u128::from(descriptor.blocks)
            || u128::from(descriptor.bytes)
                > 256 + 51 * u128::from(descriptor.states) + 81 * u128::from(descriptor.blocks)
        {
            return Err("invalid shard descriptor, counts, or checksum".into());
        }
        Ok(Some(descriptor))
    }
}
pub(super) fn greater(a: Option<GraphKey>, b: GraphKey) -> Option<GraphKey> {
    Some(a.map(|a| if key(a) > key(b) { a } else { b }).unwrap_or(b))
}
