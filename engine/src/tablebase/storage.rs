use super::{HEADER_BYTES, index, validate_chunk_entries};
use crate::checksum::update as checksum;
use crate::geometry::Geometry;
use crate::{BoardSize, Error, Move};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAGIC: &[u8; 8] = b"R818TB01";
const VERSION: u32 = 1;
const MANIFEST: &str = "tablebase.r818";

fn io_error(context: impl std::fmt::Display, error: impl std::fmt::Display) -> Error {
    Error(format!("tablebase {context}: {error}"))
}

#[derive(Clone, Debug)]
pub struct Database {
    root: PathBuf,
    size: BoardSize,
    chunk_entries: u64,
}

impl Database {
    pub fn create(
        root: impl AsRef<Path>,
        size: BoardSize,
        chunk_entries: u64,
    ) -> Result<Self, Error> {
        validate_chunk_entries(chunk_entries)?;
        let root = root.as_ref();
        fs::create_dir_all(root).map_err(|e| io_error(root.display(), e))?;
        let manifest = root.join(MANIFEST);
        let contents = format!(
            "romans818-tablebase 1\nsize {}\nchunk_entries {chunk_entries}\nindex colex-remaining-v1\nvalue mover-margin-i8\n",
            size.side()
        );
        if !manifest
            .try_exists()
            .map_err(|e| io_error(manifest.display(), e))?
        {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let temporary = root.join(format!(
                ".manifest-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            let result = (|| -> std::io::Result<()> {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)?;
                file.write_all(contents.as_bytes())?;
                file.sync_all()?;
                drop(file);
                match fs::hard_link(&temporary, &manifest) {
                    Ok(()) => File::open(root)?.sync_all(),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                    Err(e) => Err(e),
                }
            })();
            let _ = fs::remove_file(&temporary);
            result.map_err(|e| io_error(manifest.display(), e))?;
        }
        let database = Self::open(root)?;
        if database.size != size || database.chunk_entries != chunk_entries {
            return Err(Error(
                "tablebase manifest does not match the requested board/chunk configuration".into(),
            ));
        }
        Ok(database)
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self, Error> {
        let root = root.as_ref().to_path_buf();
        let path = root.join(MANIFEST);
        let contents = fs::read_to_string(&path).map_err(|e| io_error(path.display(), e))?;
        let lines: Vec<_> = contents.lines().collect();
        if lines.len() != 5
            || lines[0] != "romans818-tablebase 1"
            || lines[3] != "index colex-remaining-v1"
            || lines[4] != "value mover-margin-i8"
        {
            return Err(Error("unsupported or corrupt tablebase manifest".into()));
        }
        let side = lines[1]
            .strip_prefix("size ")
            .ok_or_else(|| Error("missing tablebase size".into()))?
            .parse()
            .map_err(|_| Error("invalid tablebase size".into()))?;
        let size = BoardSize::new(side)?;
        let chunk_entries = lines[2]
            .strip_prefix("chunk_entries ")
            .ok_or_else(|| Error("missing chunk entries".into()))?
            .parse()
            .map_err(|_| Error("invalid chunk entries".into()))?;
        validate_chunk_entries(chunk_entries)?;
        Ok(Self {
            root,
            size,
            chunk_entries,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn size(&self) -> BoardSize {
        self.size
    }
    pub fn chunk_entries(&self) -> u64 {
        self.chunk_entries
    }
    pub fn layer_states(&self, remaining: u8) -> Result<u64, Error> {
        let count = index::combinations(self.size.edge_count(), remaining);
        if count == 0 {
            Err(Error(
                "tablebase layer exceeds the board's edge count".into(),
            ))
        } else {
            Ok(count)
        }
    }
    pub fn chunk_len(&self, remaining: u8, start: u64) -> Result<u64, Error> {
        let states = self.layer_states(remaining)?;
        if start % self.chunk_entries != 0 || start >= states {
            return Err(Error("invalid tablebase chunk start".into()));
        }
        Ok(self.chunk_entries.min(states - start))
    }
    pub fn chunk_path(&self, remaining: u8, start: u64) -> PathBuf {
        self.root
            .join(format!("layer-{remaining:02}"))
            .join(format!("chunk-{start:018}.tb"))
    }

    pub(crate) fn read_chunk(&self, remaining: u8, start: u64) -> Result<Option<Vec<u8>>, Error> {
        let count = self.chunk_len(remaining, start)?;
        let path = self.chunk_path(remaining, start);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(path.display(), e)),
        };
        if file
            .metadata()
            .map_err(|e| io_error(path.display(), e))?
            .len()
            != HEADER_BYTES + count
        {
            return Err(Error(format!(
                "tablebase chunk has the wrong length: {}",
                path.display()
            )));
        }
        let mut header = [0u8; HEADER_BYTES as usize];
        file.read_exact(&mut header)
            .map_err(|e| io_error(path.display(), e))?;
        let number = |offset| {
            u64::from_le_bytes(header[offset..offset + 8].try_into().expect("header field"))
        };
        if &header[..8] != MAGIC
            || u32::from_le_bytes(header[8..12].try_into().unwrap()) != VERSION
            || header[12] != self.size.side()
            || header[13] != remaining
            || header[14..16] != [0, 0]
            || number(16) != start
            || number(24) != count
            || header[40..].iter().any(|b| *b != 0)
        {
            return Err(Error(format!(
                "invalid tablebase chunk header: {}",
                path.display()
            )));
        }
        let mut payload = vec![0; count as usize];
        file.read_exact(&mut payload)
            .map_err(|e| io_error(path.display(), e))?;
        let crc = checksum(checksum(0, &header[..32]), &payload);
        if crc != number(32) {
            return Err(Error(format!(
                "tablebase checksum mismatch: {}",
                path.display()
            )));
        }
        if payload.iter().any(|v| !(-25..=25).contains(&(*v as i8))) {
            return Err(Error(format!(
                "tablebase value outside valid range: {}",
                path.display()
            )));
        }
        Ok(Some(payload))
    }

    pub(crate) fn write_chunk(
        &self,
        remaining: u8,
        start: u64,
        payload: &[u8],
    ) -> Result<(), Error> {
        if payload.len() as u64 != self.chunk_len(remaining, start)? {
            return Err(Error("incorrect tablebase chunk payload length".into()));
        }
        let path = self.chunk_path(remaining, start);
        let parent = path.parent().expect("chunk parent");
        fs::create_dir_all(parent).map_err(|e| io_error(parent.display(), e))?;
        let mut header = [0u8; HEADER_BYTES as usize];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&VERSION.to_le_bytes());
        header[12] = self.size.side();
        header[13] = remaining;
        header[16..24].copy_from_slice(&start.to_le_bytes());
        header[24..32].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        let crc = checksum(checksum(0, &header[..32]), payload);
        header[32..40].copy_from_slice(&crc.to_le_bytes());
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let temporary = parent.join(format!(
            ".pending-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| io_error(temporary.display(), e))?;
        let result = (|| -> std::io::Result<()> {
            file.write_all(&header)?;
            file.write_all(payload)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &path)?;
            File::open(parent)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|e| io_error(path.display(), e))
    }

    /// Verify headers, checksums, and completeness without evaluating games.
    /// The caller supplies a chunk-work limit so a status check stays bounded.
    pub fn inspect(&self, max_remaining: u8, max_chunks: u64) -> Result<Inspection, Error> {
        self.layer_states(max_remaining)?;
        let mut report = Inspection::default();
        for layer in 0..=max_remaining {
            let states = self.layer_states(layer)?;
            let mut start = 0;
            while start < states {
                if report.checked_chunks >= max_chunks {
                    report.truncated = true;
                    return Ok(report);
                }
                report.checked_chunks += 1;
                if let Some(payload) = self.read_chunk(layer, start)? {
                    report.present_chunks += 1;
                    report.present_states += payload.len() as u64;
                } else {
                    report.missing_chunks += 1;
                }
                start += self.chunk_entries;
            }
        }
        Ok(report)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Inspection {
    pub checked_chunks: u64,
    pub present_chunks: u64,
    pub missing_chunks: u64,
    pub present_states: u64,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderStats {
    pub cache_hits: u64,
    pub chunk_reads: u64,
    pub bytes_read: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ValueVerification {
    pub checked_chunks: u64,
    pub checked_states: u64,
    pub missing_chunks: u64,
    pub transitions: u128,
    pub truncated: bool,
}
struct Cached {
    layer: u8,
    start: u64,
    payload: Vec<u8>,
}

pub struct Reader {
    database: Database,
    cache: VecDeque<Cached>,
    capacity: usize,
    resident_bytes: usize,
    stats: ReaderStats,
    geometry: Geometry,
    layers: [bool; 61],
}

#[derive(Clone, Copy, Debug)]
pub struct Probe {
    pub value: i16,
    pub best_move: Option<Move>,
}

impl Reader {
    pub fn new(database: Database, cache_bytes: usize) -> Result<Self, Error> {
        if cache_bytes < database.chunk_entries as usize {
            return Err(Error(
                "tablebase cache must hold at least one complete chunk".into(),
            ));
        }
        let geometry = Geometry::new(database.size);
        let mut reader = Self {
            database,
            cache: VecDeque::new(),
            capacity: cache_bytes,
            resident_bytes: 0,
            stats: ReaderStats::default(),
            geometry,
            layers: [false; 61],
        };
        reader.refresh()?;
        Ok(reader)
    }
    pub fn database(&self) -> &Database {
        &self.database
    }
    pub fn stats(&self) -> ReaderStats {
        self.stats
    }
    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.resident_bytes = 0;
    }
    pub fn refresh(&mut self) -> Result<(), Error> {
        self.clear_cache();
        self.layers.fill(false);
        for entry in fs::read_dir(&self.database.root)
            .map_err(|e| io_error(self.database.root.display(), e))?
        {
            let entry = entry.map_err(|e| io_error("directory listing", e))?;
            if entry
                .file_type()
                .map_err(|e| io_error(entry.path().display(), e))?
                .is_dir()
            {
                if let Some(layer) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix("layer-"))
                    .and_then(|s| s.parse::<u8>().ok())
                {
                    if layer <= self.database.size.edge_count() {
                        self.layers[layer as usize] = true;
                    }
                }
            }
        }
        Ok(())
    }
    pub(crate) fn note_layer(&mut self, layer: u8) {
        self.layers[layer as usize] = true;
    }
    pub fn lookup(&mut self, drawn: u64) -> Result<Option<i8>, Error> {
        if drawn & !self.database.size.edge_mask() != 0 {
            return Err(Error("tablebase probe contains out-of-board edges".into()));
        }
        let remaining = self.database.size.edge_mask() ^ drawn;
        if remaining == 0 {
            return Ok(Some(0));
        }
        self.lookup_rank(
            remaining.count_ones() as u8,
            index::rank_unchecked(remaining),
        )
    }
    pub(crate) fn lookup_rank(&mut self, layer: u8, rank: u64) -> Result<Option<i8>, Error> {
        if rank >= self.database.layer_states(layer)? {
            return Err(Error("tablebase probe rank exceeds layer".into()));
        }
        if layer == 0 {
            return Ok(Some(0));
        }
        if !self.layers[layer as usize] {
            return Ok(None);
        }
        let start = rank / self.database.chunk_entries * self.database.chunk_entries;
        if let Some(slot) = self
            .cache
            .iter()
            .position(|c| c.layer == layer && c.start == start)
        {
            let cached = self.cache.remove(slot).expect("cache slot");
            let value = cached.payload[(rank - start) as usize] as i8;
            self.cache.push_front(cached);
            self.stats.cache_hits += 1;
            return Ok(Some(value));
        }
        let Some(payload) = self.database.read_chunk(layer, start)? else {
            return Ok(None);
        };
        self.stats.chunk_reads += 1;
        self.stats.bytes_read += payload.len() as u64 + HEADER_BYTES;
        while self.resident_bytes + payload.len() > self.capacity {
            self.resident_bytes -= self.cache.pop_back().expect("nonempty cache").payload.len();
        }
        let value = payload[(rank - start) as usize] as i8;
        self.resident_bytes += payload.len();
        self.cache.push_front(Cached {
            layer,
            start,
            payload,
        });
        Ok(Some(value))
    }

    /// A score alone does not certify a recommended move. Check the local
    /// Bellman maximum and recover a legal optimal child before an exact hit.
    pub fn probe(&mut self, drawn: u64) -> Result<Option<Probe>, Error> {
        let Some(value) = self.lookup(drawn)? else {
            return Ok(None);
        };
        let mut remaining = self.database.size.edge_mask() ^ drawn;
        if remaining == 0 {
            return Ok(Some(Probe {
                value: 0,
                best_move: None,
            }));
        }
        let mut missing = false;
        let mut best = i16::MIN;
        let mut best_move = None;
        while remaining != 0 {
            let edge = remaining.trailing_zeros() as u8;
            remaining &= remaining - 1;
            let captures = i16::from(self.geometry.captures(drawn, edge));
            if let Some(child) = self.lookup(drawn | (1 << edge))? {
                let gain = if captures > 0 {
                    captures + i16::from(child)
                } else {
                    -i16::from(child)
                };
                if gain > best {
                    best = gain;
                    best_move = Some(self.geometry.moves[edge as usize]);
                }
            } else {
                missing = true;
            }
        }
        if missing {
            return Ok(None);
        }
        if best != i16::from(value) {
            return Err(Error("tablebase value disagrees with its Bellman maximum; verify or rebuild the database".into()));
        }
        Ok(Some(Probe {
            value: best,
            best_move,
        }))
    }

    /// Check the complete Bellman recurrence, not merely the byte checksums.
    /// Separate state and chunk limits bound verification of sparse databases.
    pub fn verify_values(
        &mut self,
        max_remaining: u8,
        max_states: u64,
        max_chunks: u64,
    ) -> Result<ValueVerification, Error> {
        self.database.layer_states(max_remaining)?;
        self.refresh()?;
        let mut report = ValueVerification::default();
        for layer in 0..=max_remaining {
            let states = self.database.layer_states(layer)?;
            let mut start = 0;
            while start < states {
                if report.checked_states >= max_states || report.checked_chunks >= max_chunks {
                    report.truncated = true;
                    return Ok(report);
                }
                report.checked_chunks += 1;
                let Some(payload) = self.database.read_chunk(layer, start)? else {
                    report.missing_chunks += 1;
                    start += self.database.chunk_entries;
                    continue;
                };
                let mut remaining = index::unrank(self.database.size.edge_count(), layer, start)?;
                for (offset, byte) in payload.iter().enumerate() {
                    if report.checked_states >= max_states {
                        report.truncated = true;
                        return Ok(report);
                    }
                    let drawn = self.geometry.all ^ remaining;
                    let mut available = remaining;
                    let mut best = if layer == 0 { 0 } else { i16::MIN };
                    while available != 0 {
                        let edge = available.trailing_zeros() as u8;
                        available &= available - 1;
                        let captured = i16::from(self.geometry.captures(drawn, edge));
                        let rank = index::rank_unchecked(remaining & !(1 << edge));
                        let child = self.lookup_rank(layer - 1, rank)?.ok_or_else(|| {
                            Error(format!(
                                "verification needs missing predecessor layer {}, rank {rank}",
                                layer - 1
                            ))
                        })?;
                        best = best.max(if captured > 0 {
                            captured + i16::from(child)
                        } else {
                            -i16::from(child)
                        });
                        report.transitions += 1;
                    }
                    if best != i16::from(*byte as i8) {
                        return Err(Error(format!(
                            "tablebase Bellman mismatch at layer {layer}, rank {}",
                            start + offset as u64
                        )));
                    }
                    report.checked_states += 1;
                    if offset + 1 < payload.len() {
                        remaining = index::next(remaining);
                    }
                }
                start += self.database.chunk_entries;
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crc64_ecma_known_vector() {
        assert_eq!(checksum(0, b"123456789"), 0x6c40_df5f_0b49_7347);
    }

    #[test]
    fn valid_checksum_does_not_replace_bellman_verification() {
        let path = std::env::temp_dir().join(format!("r818-wrong-values-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let database = Database::create(&path, BoardSize::new(1).unwrap(), 16).unwrap();
        // Every one-edge remainder on a one-box board is worth +1. These
        // deliberately wrong zeros have a completely valid file checksum.
        database.write_chunk(0, 0, &[0]).unwrap();
        database.write_chunk(1, 0, &[0; 4]).unwrap();
        assert!(database.inspect(1, 10).is_ok());
        let error = Reader::new(database, 16)
            .unwrap()
            .verify_values(1, 10, 10)
            .unwrap_err();
        assert!(error.to_string().contains("Bellman mismatch"));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn a_matching_suboptimal_child_is_not_an_exact_tablebase_hit() {
        let path = std::env::temp_dir().join(format!("r818-nonmax-value-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let size = BoardSize::new(2).unwrap();
        let database = Database::create(&path, size, 128).unwrap();
        let moves: [Move; 3] = [
            "AB".parse().unwrap(),
            "BA".parse().unwrap(),
            "ED".parse().unwrap(),
        ];
        let remaining = moves
            .iter()
            .fold(0, |mask, mv| mask | (1u64 << mv.index(size).unwrap()));
        let mut children = vec![0; 66];
        for mv in moves {
            let child = remaining & !(1 << mv.index(size).unwrap());
            // AB+BA leaves a two-edge single-box sacrifice (-1). Either
            // edge paired with the disjoint ED is two immediate boxes (+2).
            children[index::rank_unchecked(child) as usize] = if mv.to_string() == "ED" {
                (-1i8) as u8
            } else {
                2
            };
        }
        database.write_chunk(2, 0, &children).unwrap();
        let mut parent = vec![0; 128];
        parent[index::rank_unchecked(remaining) as usize] = (-2i8) as u8;
        database.write_chunk(3, 0, &parent).unwrap();
        let mut reader = Reader::new(database, 256).unwrap();
        let drawn = size.edge_mask() ^ remaining;
        assert_eq!(reader.lookup(drawn).unwrap(), Some(-2));
        // Opening AB really achieves -2, but taking ED achieves 0. Merely
        // finding a child matching the wrong stored score would choose badly.
        assert!(
            reader
                .probe(drawn)
                .unwrap_err()
                .to_string()
                .contains("Bellman maximum")
        );
        std::fs::remove_dir_all(path).unwrap();
    }
}
