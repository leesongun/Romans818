use super::*;
use shark_engine::tablebase::index;

pub(super) type Bucket = [u8; 9];
pub(super) const UNSOLVED: u8 = 127;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    pub version: u8,
    pub graph: Config,
    pub size: BoardSize,
    pub drawn: u64,
    pub core_drawn: u64,
    pub hash_bits: u8,
}
impl Identity {
    pub(super) fn validate(&self, branches: u64) -> Result<()> {
        if self.graph.branches > branches {
            return Err("position store requires a larger labeling budget".into());
        }
        let original = Graph::from_drawn(self.size, self.drawn)?.canonicalize(self.graph.branches);
        let (core, drawn) =
            self.graph
                .normalization
                .apply_drawn(self.size, self.drawn, self.graph.branches)?;
        if !original.complete
            || !core.complete
            || original.key != self.graph.input
            || core.key != self.graph.root
            || core.captures != self.graph.captures
            || drawn != self.core_drawn
        {
            return Err("position-store normalized root is inconsistent".into());
        }
        Ok(())
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = if self.version == 2 {
            b"R818PX02"
        } else {
            b"R818PX01"
        }
        .to_vec();
        bytes.extend([self.size.side(), self.hash_bits]);
        bytes.resize(16, 0);
        bytes.extend(self.drawn.to_le_bytes());
        bytes.extend(self.core_drawn.to_le_bytes());
        bytes.extend(self.graph.encode());
        bytes
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 152
            || (&bytes[..8] != b"R818PX01" && &bytes[..8] != b"R818PX02")
            || bytes[9] > 64
            || bytes[10..16].iter().any(|b| *b != 0)
        {
            return Err("invalid position-store identity/version".into());
        }
        let result = Self {
            version: if &bytes[..8] == b"R818PX02" { 2 } else { 1 },
            size: BoardSize::new(bytes[8])?,
            hash_bits: bytes[9],
            drawn: u64::from_le_bytes(bytes[16..24].try_into()?),
            core_drawn: u64::from_le_bytes(bytes[24..32].try_into()?),
            graph: Config::decode(&bytes[32..])?,
        };
        Graph::from_drawn(result.size, result.drawn)?;
        Graph::from_drawn(result.size, result.core_drawn)?;
        Ok(result)
    }
    pub fn bucket(&self, key: GraphKey) -> Bucket {
        let hash = crate::format::fingerprint(key);
        let hash = if self.hash_bits == 64 {
            hash
        } else {
            hash & ((1u64 << self.hash_bits) - 1)
        };
        let mut bucket = [0; 9];
        bucket[0] = key.graph().expect("validated graph identity").edge_count();
        bucket[1..].copy_from_slice(&hash.to_be_bytes());
        bucket
    }
    pub fn width(&self, remaining: u8) -> usize {
        let maximum = index::combinations(self.size.edge_count(), remaining).saturating_sub(1);
        (64 - maximum.leading_zeros() as usize).div_ceil(8)
    }
    pub fn encode_row(&self, drawn: u64, value: Option<i16>) -> Result<Vec<u8>> {
        if drawn & !self.size.edge_mask() != 0 {
            return Err("representative contains edges outside the board".into());
        }
        let remaining = self.size.edge_mask() & !drawn;
        let rank = index::rank(remaining, self.size.edge_count())?;
        let width = self.width(remaining.count_ones() as u8);
        let mut bytes = rank.to_be_bytes()[8 - width..].to_vec();
        bytes.push(value.map(|v| v as i8 as u8).unwrap_or(UNSOLVED));
        Ok(bytes)
    }
    pub fn rank(&self, bucket: Bucket, bytes: &[u8]) -> Result<u64> {
        if bucket[0] > self.size.edge_count() || bytes.len() != self.width(bucket[0]) + 1 {
            return Err("invalid position-store record length/layer".into());
        }
        let width = bytes.len() - 1;
        let mut field = [0; 8];
        field[8 - width..].copy_from_slice(&bytes[..width]);
        let rank = u64::from_be_bytes(field);
        if rank >= index::combinations(self.size.edge_count(), bucket[0]) {
            return Err("position-store rank exceeds its layer".into());
        }
        Ok(rank)
    }
    pub fn decode_row(&self, bucket: Bucket, bytes: &[u8]) -> Result<Row> {
        let rank = self.rank(bucket, bytes)?;
        let remaining = index::unrank(self.size.edge_count(), bucket[0], rank)?;
        let drawn = self.size.edge_mask() ^ remaining;
        let canonical = Graph::from_drawn(self.size, drawn)?.canonicalize(self.graph.branches);
        if !canonical.complete {
            return Err("position-store representative exceeded its labeling budget".into());
        }
        if self.bucket(canonical.key) != bucket {
            return Err("position-store bucket disagrees with reconstructed graph identity".into());
        }
        let code = bytes[bytes.len() - 1];
        let value = (code != UNSOLVED).then_some(i16::from(code as i8));
        if value.is_some_and(|v| {
            v.abs() > i16::from(canonical.coins) || (v - i16::from(canonical.coins)) % 2 != 0
        }) {
            return Err("position-store score exceeds its coins or has wrong parity".into());
        }
        Ok(Row {
            bucket,
            rank,
            drawn,
            canonical,
            value,
            encoded: bytes.to_vec(),
        })
    }
}

pub(super) struct Row {
    pub bucket: Bucket,
    pub rank: u64,
    pub drawn: u64,
    pub canonical: shark_engine::topology::Canonical,
    pub value: Option<i16>,
    pub encoded: Vec<u8>,
}
impl Row {
    pub fn cursor(&self) -> crate::format::DiskKey {
        let mut cursor = [0; 49];
        cursor[..9].copy_from_slice(&self.bucket);
        cursor[9..17].copy_from_slice(&self.rank.to_be_bytes());
        cursor
    }
}
pub(super) fn cursor(bytes: &[u8; 49]) -> Result<(Bucket, u64)> {
    if bytes[17..].iter().any(|b| *b != 0) {
        return Err("invalid position-store checkpoint cursor padding".into());
    }
    Ok((
        bytes[..9].try_into()?,
        u64::from_be_bytes(bytes[9..17].try_into()?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shark_engine::tablebase::index;
    fn config(size: BoardSize) -> Identity {
        Identity {
            version: 1,
            graph: Config::new(
                Graph::from_drawn(size, 0).unwrap(),
                Normalization::None,
                256,
            )
            .unwrap(),
            size,
            drawn: 0,
            core_drawn: 0,
            hash_bits: 64,
        }
    }
    #[test]
    fn colex_records_fit_eight_rank_bytes_and_reject_noncanonical_encodings() {
        let c = config(BoardSize::FIVE);
        assert_eq!(c.width(30), 8);
        assert_eq!(c.width(0), 0);
        assert_eq!(c.width(60), 0);
        for remaining in 0..=60 {
            let count = index::combinations(60, remaining);
            for rank in [0, count / 2, count - 1] {
                let undrawn = index::unrank(60, remaining, rank).unwrap();
                let drawn = c.size.edge_mask() ^ undrawn;
                let canonical = Graph::from_drawn(c.size, drawn).unwrap().canonicalize(256);
                if !canonical.complete {
                    continue;
                }
                let encoded = c.encode_row(drawn, None).unwrap();
                assert!(encoded.len() <= 9);
                let bucket = c.bucket(canonical.key);
                let row = c.decode_row(bucket, &encoded).unwrap();
                assert_eq!(row.drawn, drawn);
                assert_eq!(row.rank, rank);
                assert_eq!(row.value, None);
                assert_eq!(cursor(&row.cursor()).unwrap(), (bucket, rank));
                let mut bad = encoded.clone();
                bad.push(0);
                assert!(c.decode_row(bucket, &bad).is_err());
                let mut wrong_hash = bucket;
                wrong_hash[8] ^= 1;
                assert!(c.decode_row(wrong_hash, &encoded).is_err());
            }
        }
        let mut outside = [0; 9];
        outside[0] = 61;
        assert!(c.rank(outside, &[0]).is_err());
        let mut end = [0; 9];
        end[0] = 1;
        assert!(c.rank(end, &[60, UNSOLVED]).is_err());
        let mut bad_cursor = [0; 49];
        bad_cursor[48] = 1;
        assert!(cursor(&bad_cursor).is_err());
        assert!(c.encode_row(1 << 60, None).is_err());
        let mut identity = c.encode();
        identity[10] = 1;
        assert!(Identity::decode(&identity).is_err());
    }
}
