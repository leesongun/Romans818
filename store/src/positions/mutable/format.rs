use super::*;
use shark_engine::checksum;

pub(super) type Part = [u8; 3];
#[derive(Clone)]
pub(super) struct Layout {
    pub base: Identity,
    pub generation: [u8; 16],
    pub bits: u8,
}
impl Layout {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = b"R818MI01".to_vec();
        b.push(self.bits);
        b.push(1); // Packed hash-suffix/rank key codec.
        b.resize(16, 0);
        b.extend(self.generation);
        b.extend(self.base.encode());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 184
            || &b[..8] != b"R818MI01"
            || b[9] != 1
            || b[10..16].iter().any(|v| *v != 0)
        {
            return Err("invalid mutable layout".into());
        }
        let l = Self {
            bits: b[8],
            generation: b[16..32].try_into()?,
            base: Identity::decode(&b[32..])?,
        };
        if l.bits > 16
            || l.bits > l.base.hash_bits
            || l.base.version != 1
            || l.generation == [0; 16]
        {
            return Err("invalid mutable routing/identity".into());
        }
        Ok(l)
    }
    pub fn validate(&self, c: &Identity, branches: u64) -> Result<()> {
        c.validate(branches)?;
        let mut base = c.clone();
        base.version = 1;
        base.graph.branches = self.base.graph.branches;
        if base != self.base || c.graph.branches < self.base.graph.branches {
            return Err("mutable layout and current source identity disagree".into());
        }
        Ok(())
    }
    pub fn part(&self, bucket: Bucket) -> Part {
        let hash = u64::from_be_bytes(bucket[1..].try_into().unwrap());
        let prefix = crate::pack::partition(hash, self.base.hash_bits, self.bits);
        [bucket[0], (prefix >> 8) as u8, prefix as u8]
    }
    pub fn check_part(&self, p: Part) -> Result<()> {
        if p[0] > self.base.size.edge_count()
            || u32::from(u16::from_be_bytes(p[1..].try_into()?)) >= 1u32 << self.bits
        {
            return Err("invalid mutable part route".into());
        }
        Ok(())
    }
    pub fn rank_bits(&self, edges: u8) -> u32 {
        let maximum =
            shark_engine::tablebase::index::combinations(self.base.size.edge_count(), edges)
                .saturating_sub(1);
        64 - maximum.leading_zeros()
    }
    pub fn rank_mask(&self, edges: u8) -> u64 {
        (1u64 << self.rank_bits(edges)) - 1
    }
    pub fn key_width(&self, edges: u8) -> usize {
        (usize::from(self.base.hash_bits - self.bits) + self.rank_bits(edges) as usize).div_ceil(8)
    }
    pub fn key(&self, bucket: Bucket, rank: u64) -> Vec<u8> {
        let hash = u64::from_be_bytes(bucket[1..].try_into().unwrap());
        let bits = self.base.hash_bits - self.bits;
        let low = if bits == 64 {
            hash
        } else {
            hash & ((1u64 << bits) - 1)
        };
        let code = (u128::from(low) << self.rank_bits(bucket[0])) | u128::from(rank);
        code.to_be_bytes()[16 - self.key_width(bucket[0])..].to_vec()
    }
    pub fn cursor(&self, c: &crate::format::DiskKey) -> Result<(Bucket, u64)> {
        let (bucket, rank) = cursor(c)?;
        let hash = u64::from_be_bytes(bucket[1..].try_into()?);
        if bucket[0] > self.base.size.edge_count()
            || rank
                >= shark_engine::tablebase::index::combinations(
                    self.base.size.edge_count(),
                    bucket[0],
                )
            || self.base.hash_bits < 64 && hash >> self.base.hash_bits != 0
        {
            return Err("invalid mutable cursor layer/rank/hash".into());
        }
        Ok((bucket, rank))
    }
    pub fn row(&self, c: &Identity, p: Part, key: &[u8], value: u8) -> Result<Row> {
        self.check_part(p)?;
        if key.len() != self.key_width(p[0]) {
            return Err("invalid mutable record width".into());
        }
        let mut field = [0; 16];
        field[16 - key.len()..].copy_from_slice(key);
        let code = u128::from_be_bytes(field);
        let rank_bits = self.rank_bits(p[0]);
        let bits = c.hash_bits - self.bits;
        if code >> (u32::from(bits) + rank_bits) != 0 {
            return Err("noncanonical mutable key padding".into());
        }
        let low = (code >> rank_bits) as u64;
        let rank = (code & u128::from(self.rank_mask(p[0]))) as u64;
        let prefix = u64::from(u16::from_be_bytes(p[1..].try_into()?));
        let hash = if bits == 64 {
            low
        } else {
            (prefix << bits) | low
        };
        let mut bucket = [0; 9];
        bucket[0] = p[0];
        bucket[1..].copy_from_slice(&hash.to_be_bytes());
        let mut encoded = rank.to_be_bytes()[8 - c.width(p[0])..].to_vec();
        encoded.push(value);
        c.decode_row(bucket, &encoded)
    }
    pub fn spec(&self, p: Part) -> Vec<u8> {
        let mut b = self.encode();
        b.extend(p);
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shark_engine::tablebase::index;

    #[test]
    fn packed_keys_preserve_physical_representatives_and_reject_invalid_bits() {
        let mut config = Identity {
            version: 1,
            graph: Config::new(
                Graph::from_drawn(BoardSize::FIVE, 0).unwrap(),
                Normalization::None,
                256,
            )
            .unwrap(),
            size: BoardSize::FIVE,
            drawn: 0,
            core_drawn: 0,
            hash_bits: 64,
        };
        let mut checked = 0;
        for edges in 0..=60 {
            let count = index::combinations(60, edges);
            for rank in [0, count / 2, count - 1] {
                let drawn = config.size.edge_mask() ^ index::unrank(60, edges, rank).unwrap();
                let canonical = Graph::from_drawn(config.size, drawn)
                    .unwrap()
                    .canonicalize(256);
                if !canonical.complete {
                    continue;
                }
                for (hash_bits, bits) in [(64, 0), (64, 4), (64, 8), (64, 12), (64, 16), (0, 0)] {
                    config.hash_bits = hash_bits;
                    let layout = Layout {
                        base: config.clone(),
                        generation: [1; 16],
                        bits,
                    };
                    let bucket = config.bucket(canonical.key);
                    let part = layout.part(bucket);
                    let key = layout.key(bucket, rank);
                    assert!(key.len() <= 16);
                    assert_eq!(key.len(), layout.key_width(edges));
                    let row = layout.row(&config, part, &key, UNSOLVED).unwrap();
                    assert_eq!(row.drawn, drawn);
                    assert_eq!(row.rank, rank);
                    assert_eq!(row.canonical.key, canonical.key);
                    assert_eq!(layout.cursor(&row.cursor()).unwrap(), (bucket, rank));
                    assert!(layout.key(bucket, 0) <= key);
                    assert!(layout.key(bucket, layout.rank_mask(edges)) >= key);
                    let mut bad = key.clone();
                    bad.push(0);
                    assert!(layout.row(&config, part, &bad, UNSOLVED).is_err());
                    let used = u32::from(hash_bits - bits) + layout.rank_bits(edges);
                    if !key.is_empty() && used % 8 != 0 {
                        let mut bad = key.clone();
                        bad[0] |= 128;
                        assert!(layout.row(&config, part, &bad, UNSOLVED).is_err());
                    }
                    let mut bad = row.cursor();
                    bad[9..17].copy_from_slice(&count.to_be_bytes());
                    assert!(layout.cursor(&bad).is_err());
                    let mut spec = layout.encode();
                    spec[9] = 0;
                    assert!(Layout::decode(&spec).is_err());
                    assert_eq!(
                        Layout::decode(&layout.encode()).unwrap().spec(part),
                        layout.spec(part)
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 900);
        config.hash_bits = 64;
        let layout = Layout {
            base: config,
            generation: [1; 16],
            bits: 4,
        };
        assert_eq!(layout.key_width(30) + 1, 16);
        let mut bad = [0; 49];
        bad[0] = 61;
        assert!(layout.cursor(&bad).is_err());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub rows: u64,
    pub sequence: u64,
    pub crc: u64,
}
impl Stats {
    pub fn encode(self) -> [u8; 24] {
        let mut b = [0; 24];
        for (slot, v) in b
            .chunks_exact_mut(8)
            .zip([self.rows, self.sequence, self.crc])
        {
            slot.copy_from_slice(&v.to_le_bytes());
        }
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 24 {
            return Err("invalid mutable shard statistics".into());
        }
        Ok(Self {
            rows: u64::from_le_bytes(b[..8].try_into()?),
            sequence: u64::from_le_bytes(b[8..16].try_into()?),
            crc: u64::from_le_bytes(b[16..].try_into()?),
        })
    }
}
#[derive(Clone)]
pub(super) struct Change {
    pub key: Vec<u8>,
    pub before: Option<u8>,
    pub after: u8,
}
impl Change {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![
            u8::from(self.before.is_some()),
            self.before.unwrap_or(0),
            self.after,
        ];
        b.extend(&self.key);
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() < 3 || b.len() > 19 || b[0] > 1 || b[0] == 0 && b[1] != 0 {
            return Err("invalid mutable journal change".into());
        }
        Ok(Self {
            key: b[3..].to_vec(),
            before: (b[0] == 1).then_some(b[1]),
            after: b[2],
        })
    }
}
#[derive(Clone)]
pub(super) struct Target {
    pub before: Option<Stats>,
    pub rows: u64,
    pub writes: u64,
    pub crc: u64,
}
impl Target {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![u8::from(self.before.is_some())];
        b.extend(self.before.unwrap_or_default().encode());
        for v in [self.rows, self.writes, self.crc] {
            b.extend(v.to_le_bytes());
        }
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 49 || b[0] > 1 || b[0] == 0 && b[1..25].iter().any(|v| *v != 0) {
            return Err("invalid mutable journal target".into());
        }
        let t = Self {
            before: if b[0] == 1 {
                Some(Stats::decode(&b[1..25])?)
            } else {
                None
            },
            rows: u64::from_le_bytes(b[25..33].try_into()?),
            writes: u64::from_le_bytes(b[33..41].try_into()?),
            crc: u64::from_le_bytes(b[41..].try_into()?),
        };
        if t.writes == 0 || t.writes > 245760 || t.rows == 0 {
            return Err("invalid mutable journal target counts".into());
        }
        Ok(t)
    }
    pub fn after(&self, seq: u64) -> Stats {
        Stats {
            rows: self.rows,
            sequence: seq,
            crc: self.crc,
        }
    }
}
#[derive(Clone)]
pub(super) struct Pending {
    pub sequence: u64,
    pub before: Progress,
    pub after: Progress,
    pub targets: u64,
    pub writes: u64,
    pub bytes: u64,
    pub last: Option<Part>,
    pub receipt: Option<u64>,
}
impl Pending {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = if self.receipt.is_some() {
            b"R818MJ02"
        } else {
            b"R818MJ01"
        }
        .to_vec();
        for v in [self.sequence, self.targets, self.writes, self.bytes] {
            b.extend(v.to_le_bytes());
        }
        b.push(u8::from(self.last.is_some()));
        b.extend(self.last.unwrap_or([0; 3]));
        b.extend(self.before.encode());
        b.extend(self.after.encode());
        if let Some(receipt) = self.receipt {
            b.extend(receipt.to_le_bytes());
        }
        let crc = checksum::update(0, &b);
        b.extend(crc.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if !((b.len() == 250 && &b[..8] == b"R818MJ01")
            || (b.len() == 258 && &b[..8] == b"R818MJ02"))
            || b[40] > 1
            || b[40] == 0 && b[41..44].iter().any(|v| *v != 0)
            || checksum::update(0, &b[..b.len() - 8])
                != u64::from_le_bytes(b[b.len() - 8..].try_into()?)
        {
            return Err("invalid mutable pending checkpoint".into());
        }
        let n = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let p = Self {
            sequence: n(8),
            targets: n(16),
            writes: n(24),
            bytes: n(32),
            last: if b[40] == 1 {
                Some(b[41..44].try_into()?)
            } else {
                None
            },
            before: Progress::decode(&b[44..143])?,
            after: Progress::decode(&b[143..242])?,
            receipt: (b.len() == 258).then(|| n(242)),
        };
        if p.sequence == 0
            || p.targets == 0
            || p.writes == 0
            || p.targets > p.writes
            || p.writes > 245760
            || p.bytes > MAX_JOURNAL
        {
            return Err("invalid mutable pending bounds".into());
        }
        Ok(p)
    }
}
pub(super) fn write_key(p: Part, ordinal: u64) -> [u8; 11] {
    let mut b = [0; 11];
    b[..3].copy_from_slice(&p);
    b[3..].copy_from_slice(&ordinal.to_be_bytes());
    b
}
pub(super) fn seed(layout: &Layout, seq: u64, p: Part) -> u64 {
    checksum::update(
        checksum::update(checksum::update(0, &layout.encode()), &seq.to_le_bytes()),
        &p,
    )
}
