//! Portable packed values for complete small graph tables. The file is not a
//! production external-memory census/checkpoint format: loading verifies and
//! retains the entire table under explicit size, work, and time limits.
use super::{
    GraphKey, GraphMove,
    capture::Normalization,
    census::{CensusLimits, ReducedTable, SolvedEntry, interrupted},
};
use crate::{Error, checksum};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const MAGIC: &[u8; 8] = b"R818GT01";
const PREFIX_MAGIC: &[u8; 8] = b"R818GT02";
const HEADER: usize = 64;

#[derive(Clone, Debug)]
pub struct LoadLimits {
    pub bytes: u64,
    pub verification: CensusLimits,
}
impl Default for LoadLimits {
    fn default() -> Self {
        Self {
            bytes: 64 << 20,
            verification: CensusLimits {
                states: 1_000_000,
                transitions: 10_000_000,
                canonical_branches: 256,
                time: Some(Duration::from_secs(30)),
                cancel: None,
            },
        }
    }
}

impl ReducedTable {
    pub fn packed_bytes(&self) -> u64 {
        HEADER as u64
            + self
                .entries
                .iter()
                .map(|entry| entry.key.compact_len() as u64 + 3)
                .sum::<u64>()
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        let payload_len = self.packed_bytes() - HEADER as u64;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(
                usize::try_from(payload_len)
                    .map_err(|_| Error("graph table exceeds address space".into()))?,
            )
            .map_err(|e| Error(format!("cannot allocate graph-table output: {e}")))?;
        for entry in &self.entries {
            payload.extend(entry.key.compact());
            payload.push(entry.value as i8 as u8);
            payload.extend(
                entry
                    .best
                    .map(GraphMove::code)
                    .unwrap_or(u16::MAX)
                    .to_le_bytes(),
            );
        }
        let mut header = [0u8; HEADER];
        let (magic, version, policy) = match self.normalization {
            Normalization::None => (MAGIC, 1u32, 0),
            Normalization::CapturePrefixes => (PREFIX_MAGIC, 2u32, 1),
        };
        header[..8].copy_from_slice(magic);
        header[8..12].copy_from_slice(&version.to_le_bytes());
        header[12] = self.max_coins;
        header[13] = self.max_edges;
        header[14] = policy;
        header[16..24].copy_from_slice(&(self.entries.len() as u64).to_le_bytes());
        header[24..32].copy_from_slice(&self.labeling_limit.to_le_bytes());
        header[32..40].copy_from_slice(&payload_len.to_le_bytes());
        let crc = checksum::update(checksum::update(0, &header[..40]), &payload);
        header[40..48].copy_from_slice(&crc.to_le_bytes());
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let temporary = parent.join(format!(
            ".graph-pending-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| Error(format!("graph table {}: {e}", temporary.display())))?;
        let result = (|| -> std::io::Result<()> {
            file.write_all(&header)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, path)?;
            #[cfg(unix)]
            File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|e| Error(format!("graph table {}: {e}", path.display())))
    }
    pub fn load(path: impl AsRef<Path>, limits: LoadLimits) -> Result<Self, Error> {
        let started = Instant::now();
        let check_time = || -> Result<(), Error> {
            if let Some(reason) = interrupted(&limits.verification, started) {
                Err(Error(format!("graph table load stopped: {reason}")))
            } else {
                Ok(())
            }
        };
        check_time()?;
        let path = path.as_ref();
        let mut file =
            File::open(path).map_err(|e| Error(format!("graph table {}: {e}", path.display())))?;
        let length = file
            .metadata()
            .map_err(|e| Error(format!("graph-table metadata: {e}")))?
            .len();
        if length < HEADER as u64 || length > limits.bytes {
            return Err(Error(
                "graph-table file length is invalid or exceeds its byte budget".into(),
            ));
        }
        let mut header = [0u8; HEADER];
        file.read_exact(&mut header)
            .map_err(|e| Error(format!("graph-table header: {e}")))?;
        let number = |offset| {
            u64::from_le_bytes(header[offset..offset + 8].try_into().expect("header field"))
        };
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        let normalization = match (&header[..8], version, header[14]) {
            (magic, 1, 0) if magic == MAGIC => Normalization::None,
            (magic, 2, 1) if magic == PREFIX_MAGIC => Normalization::CapturePrefixes,
            _ => {
                return Err(Error(
                    "invalid or unsupported graph-table normalization/version".into(),
                ));
            }
        };
        if header[12] > 25
            || header[13] > 100
            || header[15] != 0
            || header[48..].iter().any(|b| *b != 0)
        {
            return Err(Error("invalid or unsupported graph-table header".into()));
        }
        let count = usize::try_from(number(16))
            .map_err(|_| Error("graph-table record count exceeds address space".into()))?;
        let payload_len = number(32);
        if count == 0
            || count > limits.verification.states
            || payload_len != length - HEADER as u64
            || u128::from(payload_len) < 4 * (count as u128)
            || u128::from(payload_len) > 51 * (count as u128)
        {
            return Err(Error(
                "graph-table count or payload length is invalid or exceeds its state budget".into(),
            ));
        }
        if number(24) > limits.verification.canonical_branches {
            return Err(Error(
                "graph table requires a larger canonicalization budget".into(),
            ));
        }
        check_time()?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(
                usize::try_from(payload_len)
                    .map_err(|_| Error("graph-table payload exceeds address space".into()))?,
            )
            .map_err(|e| Error(format!("cannot allocate graph-table input: {e}")))?;
        payload.resize(payload_len as usize, 0);
        file.read_exact(&mut payload)
            .map_err(|e| Error(format!("graph-table payload: {e}")))?;
        let mut extra = [0];
        if file
            .read(&mut extra)
            .map_err(|e| Error(format!("graph-table trailer: {e}")))?
            != 0
        {
            return Err(Error("graph table changed length while reading".into()));
        }
        if checksum::update(checksum::update(0, &header[..40]), &payload) != number(40) {
            return Err(Error("graph-table checksum mismatch".into()));
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|e| Error(format!("cannot allocate graph-table records: {e}")))?;
        let mut cursor = 0;
        let mut max_coins = 0;
        let mut max_edges = 0;
        for _ in 0..count {
            check_time()?;
            let n = usize::from(
                *payload
                    .get(cursor)
                    .ok_or_else(|| Error("truncated graph record".into()))?,
            );
            if n > 25 {
                return Err(Error("invalid graph record coin count".into()));
            }
            let key_len = 1 + (3 * n + n * n.saturating_sub(1) / 2).div_ceil(8);
            let end = cursor + key_len + 3;
            let record = payload
                .get(cursor..end)
                .ok_or_else(|| Error("truncated graph record".into()))?;
            let key = GraphKey::from_compact(&record[..key_len])?;
            if entries
                .last()
                .is_some_and(|previous: &SolvedEntry| previous.key >= key)
            {
                return Err(Error(
                    "graph-table keys are not strictly sorted and unique".into(),
                ));
            }
            let value = i16::from(record[key_len] as i8);
            let code = u16::from_le_bytes(record[key_len + 1..].try_into().unwrap());
            let best = if code == u16::MAX {
                None
            } else {
                Some(
                    GraphMove::from_code(code)
                        .ok_or_else(|| Error("invalid graph-table action code".into()))?,
                )
            };
            if value.abs() > n as i16 || (value + n as i16) % 2 != 0 {
                return Err(Error("invalid graph-table margin or parity".into()));
            }
            let graph = key.graph()?;
            max_coins = max_coins.max(graph.coins());
            max_edges = max_edges.max(graph.edge_count());
            entries.push(SolvedEntry { key, value, best });
            cursor = end;
        }
        if cursor != payload.len() || max_coins != header[12] || max_edges != header[13] {
            return Err(Error(
                "graph-table coverage metadata or trailing data is inconsistent".into(),
            ));
        }
        let table = Self {
            entries,
            max_coins,
            max_edges,
            labeling_limit: number(24),
            normalization,
        };
        let mut verification = limits.verification;
        verification.time = verification
            .time
            .map(|limit| limit.saturating_sub(started.elapsed()));
        table.verify(verification)?;
        Ok(table)
    }
}
