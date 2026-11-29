use crate::{
    Result,
    format::{Config, DiskKey, decode_key, key},
};
use shark_engine::{checksum, topology::GraphKey};

pub(super) const HEADER: usize = 256;
pub(super) const INDEX: usize = 81;
pub(super) const MAX_BLOCK: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PartScope {
    pub generation: [u8; 16],
    pub layer: u8,
    pub bits: u8,
    pub hash_bits: u8,
    pub prefix: u16,
}
impl PartScope {
    pub fn valid(self) -> bool {
        self.layer <= 100
            && self.bits <= 16
            && self.hash_bits <= 64
            && self.bits <= self.hash_bits
            && u32::from(self.prefix) < (1u32 << self.bits)
    }
    pub fn contains(self, graph: GraphKey) -> bool {
        if graph.graph().expect("validated graph").edge_count() != self.layer {
            return false;
        }
        self.prefix == partition(crate::format::fingerprint(graph), self.hash_bits, self.bits)
    }
}
pub(crate) fn partition(hash: u64, hash_bits: u8, bits: u8) -> u16 {
    if bits == 0 {
        0
    } else {
        ((hash >> (hash_bits - bits)) & ((1u64 << bits) - 1)) as u16
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    Closed,
    Part(PartScope),
}
pub(crate) fn identity(config: &Config, scope: Scope) -> u64 {
    let crc = checksum::update(0, &config.encode());
    if let Scope::Part(p) = scope {
        let crc = checksum::update(crc, &[p.hash_bits, p.layer, p.bits]);
        checksum::update(
            checksum::update(crc, &p.prefix.to_le_bytes()),
            &p.generation,
        )
    } else {
        crc
    }
}

#[derive(Clone)]
pub(super) struct Header {
    pub scope: Scope,
    pub config: Config,
    pub states: u64,
    pub blocks: u64,
    pub index_offset: u64,
    pub file_bytes: u64,
    pub block_entries: u32,
    pub max_coins: u8,
    pub max_edges: u8,
    pub source_root_covered: bool,
    pub probe_root: GraphKey,
}
impl Header {
    pub fn encode(&self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        bytes[..8].copy_from_slice(b"R818GP02");
        bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
        bytes[16..136].copy_from_slice(&self.config.encode());
        for (slot, value) in bytes[136..168].chunks_exact_mut(8).zip([
            self.states,
            self.blocks,
            self.index_offset,
            self.file_bytes,
        ]) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
        bytes[168..172].copy_from_slice(&self.block_entries.to_le_bytes());
        bytes[172..176].copy_from_slice(&(INDEX as u32).to_le_bytes());
        bytes[176] = 1; // Complete, closed, Bellman-checked export; no partial publication.
        bytes[177] = self.max_coins;
        bytes[178] = self.max_edges;
        bytes[179] = u8::from(self.source_root_covered);
        if let Scope::Part(p) = self.scope {
            bytes[..8].copy_from_slice(b"R818GP03");
            bytes[8..12].copy_from_slice(&3u32.to_le_bytes());
            bytes[176] = 2;
            bytes[179] = p.hash_bits;
            bytes[180] = p.layer;
            bytes[181] = p.bits;
            bytes[182..184].copy_from_slice(&p.prefix.to_le_bytes());
            bytes[240..256].copy_from_slice(&p.generation);
        }
        for (slot, word) in bytes[192..240]
            .chunks_exact_mut(8)
            .zip(self.probe_root.words())
        {
            slot.copy_from_slice(&word.to_be_bytes());
        }
        let crc = checksum::update(0, &bytes);
        bytes[184..192].copy_from_slice(&crc.to_le_bytes());
        bytes
    }
    pub fn decode(mut bytes: [u8; HEADER], actual_bytes: u64, branch_limit: u64) -> Result<Self> {
        let crc = u64::from_le_bytes(bytes[184..192].try_into()?);
        bytes[184..192].fill(0);
        let scope = if &bytes[..8] == b"R818GP02"
            && u32::from_le_bytes(bytes[8..12].try_into()?) == 2
            && bytes[176] == 1
            && bytes[179] <= 1
            && bytes[180..184]
                .iter()
                .chain(bytes[240..].iter())
                .all(|b| *b == 0)
        {
            Scope::Closed
        } else if &bytes[..8] == b"R818GP03"
            && u32::from_le_bytes(bytes[8..12].try_into()?) == 3
            && bytes[176] == 2
        {
            let p = PartScope {
                generation: bytes[240..256].try_into()?,
                layer: bytes[180],
                bits: bytes[181],
                hash_bits: bytes[179],
                prefix: u16::from_le_bytes(bytes[182..184].try_into()?),
            };
            if !p.valid() {
                return Err("invalid graph-part scope".into());
            }
            Scope::Part(p)
        } else {
            return Err("invalid graph-pack kind, version, or scope".into());
        };
        if u32::from_le_bytes(bytes[12..16].try_into()?) != HEADER as u32
            || u32::from_le_bytes(bytes[172..176].try_into()?) != INDEX as u32
            || bytes[177] > 25
            || bytes[178] > 100
            || checksum::update(0, &bytes) != crc
        {
            return Err("invalid graph-pack header, version, or checksum".into());
        }
        let config = Config::decode(&bytes[16..136])?;
        if config.branches > branch_limit {
            return Err("graph pack requires a larger labeling budget".into());
        }
        let field = |i| u64::from_le_bytes(bytes[i..i + 8].try_into().expect("fixed header field"));
        let result = Self {
            scope,
            config,
            states: field(136),
            blocks: field(144),
            index_offset: field(152),
            file_bytes: field(160),
            block_entries: u32::from_le_bytes(bytes[168..172].try_into()?),
            max_coins: bytes[177],
            max_edges: bytes[178],
            source_root_covered: scope == Scope::Closed && bytes[179] == 1,
            probe_root: GraphKey::from_words(std::array::from_fn(|i| {
                u64::from_be_bytes(
                    bytes[192 + 8 * i..200 + 8 * i]
                        .try_into()
                        .expect("fixed probe key field"),
                )
            }))?,
        };
        if result.states == 0
            || matches!(scope,Scope::Part(p) if result.max_edges != p.layer || !p.contains(result.probe_root))
            || result.block_entries == 0
            || result.block_entries > MAX_BLOCK
            || (result.max_edges == 0 && result.states != 1)
            || result.probe_root.graph()?.coins() > result.max_coins
            || result.probe_root.graph()?.edge_count() > result.max_edges
            || (result.source_root_covered
                && (result.config.root.graph()?.coins() > result.max_coins
                    || result.config.root.graph()?.edge_count() > result.max_edges))
            || result.blocks != result.states.div_ceil(u64::from(result.block_entries))
            || result.file_bytes != actual_bytes
            || u128::from(result.index_offset) + u128::from(result.blocks) * (INDEX as u128)
                != u128::from(actual_bytes)
            || u128::from(result.index_offset) < HEADER as u128 + 4 * u128::from(result.states)
            || u128::from(result.index_offset) > HEADER as u128 + 51 * u128::from(result.states)
        {
            return Err("invalid graph-pack counts, block size, or file length".into());
        }
        // Parts are accessible only through a matching catalog, which validates
        // the shared source and semantic anchor once. Their complete records
        // are still checked by global verification. Repeating the source's
        // canonical labeling on every bounded-cache reopen is unnecessary.
        if result.scope == Scope::Closed {
            let normalized = result
                .config
                .normalization
                .apply(result.config.input.graph()?, result.config.branches);
            if !normalized.complete
                || normalized.key != result.config.root
                || normalized.captures != result.config.captures
            {
                return Err("graph-pack root normalization is inconsistent".into());
            }
            let probe = result
                .config
                .normalization
                .apply(result.probe_root.graph()?, result.config.branches);
            if !probe.complete || probe.captures != 0 || probe.key != result.probe_root {
                return Err("graph-pack verification root is not a canonical normal form".into());
            }
        }
        Ok(result)
    }
    pub fn identity(&self) -> u64 {
        identity(&self.config, self.scope)
    }
    pub fn count(&self, ordinal: u64) -> Result<u32> {
        if ordinal >= self.blocks {
            return Err("graph-pack block ordinal is out of range".into());
        }
        Ok((self.states - ordinal * u64::from(self.block_entries))
            .min(u64::from(self.block_entries)) as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Record {
    pub key: DiskKey,
    pub value: i8,
}
pub(super) fn score(graph: GraphKey, value: i8) -> Result<()> {
    let n = i16::from(graph.graph()?.coins());
    let v = i16::from(value);
    if v.abs() > n || (v - n) % 2 != 0 {
        return Err("graph-pack score exceeds its coins or has wrong parity".into());
    }
    Ok(())
}
pub(super) fn encode_block(records: &[Record]) -> Vec<u8> {
    let mut previous = Vec::new();
    let mut payload = Vec::new();
    for record in records {
        let compact = decode_key(&record.key).expect("validated record").compact();
        let shared = previous
            .iter()
            .zip(&compact)
            .take_while(|(a, b)| a == b)
            .count();
        payload.push(shared as u8);
        payload.push((compact.len() - shared) as u8);
        payload.extend(&compact[shared..]);
        payload.push(record.value as u8);
        previous = compact;
    }
    payload
}
pub(super) fn decode_block(payload: &[u8], first: DiskKey, count: u32) -> Result<Vec<Record>> {
    if count == 0
        || count > MAX_BLOCK
        || payload.len() < count as usize * 4
        || payload.len() > count as usize * 51
    {
        return Err("invalid graph-pack block size".into());
    }
    let mut result: Vec<Record> = Vec::new();
    result.try_reserve_exact(count as usize)?;
    let mut previous = Vec::new();
    let mut cursor = 0;
    for _ in 0..count {
        let shared = usize::from(*payload.get(cursor).ok_or("truncated graph-pack prefix")?);
        let suffix = usize::from(
            *payload
                .get(cursor + 1)
                .ok_or("truncated graph-pack suffix")?,
        );
        cursor += 2;
        if shared > previous.len() || suffix == 0 || shared + suffix > 48 {
            return Err("invalid graph-pack prefix/suffix length".into());
        }
        let end = cursor + suffix;
        let mut compact = previous[..shared].to_vec();
        compact.extend(payload.get(cursor..end).ok_or("truncated graph-pack key")?);
        let graph = GraphKey::from_compact(&compact)?;
        let value = *payload.get(end).ok_or("truncated graph-pack score")? as i8;
        score(graph, value)?;
        let disk = key(graph);
        if result.last().is_some_and(|r| r.key >= disk) {
            return Err("graph-pack keys are not strictly sorted and unique".into());
        }
        result.push(Record { key: disk, value });
        cursor = end + 1;
        previous = compact;
    }
    if cursor != payload.len() || result[0].key != first {
        return Err("graph-pack block boundary or first key mismatch".into());
    }
    Ok(result)
}

#[derive(Clone, Copy)]
pub(super) struct Index {
    pub first: DiskKey,
    pub offset: u64,
    pub bytes: u32,
    pub count: u32,
    pub crc: u64,
}
impl Index {
    pub fn encode(self, identity: u64, ordinal: u64) -> [u8; INDEX] {
        let mut bytes = [0; INDEX];
        bytes[..49].copy_from_slice(&self.first);
        bytes[49..57].copy_from_slice(&self.offset.to_le_bytes());
        bytes[57..61].copy_from_slice(&self.bytes.to_le_bytes());
        bytes[61..65].copy_from_slice(&self.count.to_le_bytes());
        bytes[65..73].copy_from_slice(&self.crc.to_le_bytes());
        let crc = checksum::update(
            checksum::update(identity, &ordinal.to_le_bytes()),
            &bytes[..73],
        );
        bytes[73..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }
    pub fn decode(bytes: [u8; INDEX], header: &Header, ordinal: u64) -> Result<Self> {
        let crc = checksum::update(
            checksum::update(header.identity(), &ordinal.to_le_bytes()),
            &bytes[..73],
        );
        if crc != u64::from_le_bytes(bytes[73..].try_into()?) {
            return Err("graph-pack index checksum mismatch".into());
        }
        let first: DiskKey = bytes[..49].try_into()?;
        decode_key(&first)?;
        let result = Self {
            first,
            offset: u64::from_le_bytes(bytes[49..57].try_into()?),
            bytes: u32::from_le_bytes(bytes[57..61].try_into()?),
            count: u32::from_le_bytes(bytes[61..65].try_into()?),
            crc: u64::from_le_bytes(bytes[65..73].try_into()?),
        };
        if result.count != header.count(ordinal)?
            || result.offset < HEADER as u64
            || u64::from(result.bytes) < 4 * u64::from(result.count)
            || u64::from(result.bytes) > 51 * u64::from(result.count)
            || u128::from(result.offset) + u128::from(result.bytes)
                > u128::from(header.index_offset)
        {
            return Err("invalid graph-pack block location/count".into());
        }
        Ok(result)
    }
    pub fn payload_crc(self, identity: u64, ordinal: u64, payload: &[u8]) -> u64 {
        checksum::update(
            checksum::update(
                checksum::update(identity, &ordinal.to_le_bytes()),
                &self.count.to_le_bytes(),
            ),
            payload,
        )
    }
}
