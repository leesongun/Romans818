use super::{Record, Scratch, codec::score};
use crate::{Result, format::decode_key, solve::Control};
use shark_engine::checksum;
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const HEADER: u64 = 32;
const ROW: u64 = 50;

#[derive(Clone, Debug)]
pub struct SortLimits {
    /// Record buffer only; merge I/O buffers, pack blocks, and the DB cache are extra.
    pub buffer_bytes: usize,
    /// Logical owned staging-file bytes; existing source/destination and FS metadata are extra.
    pub scratch_bytes: u64,
    /// Maximum simultaneously open input runs, from 2 through 64.
    pub merge_fan_in: usize,
}
impl Default for SortLimits {
    fn default() -> Self {
        Self {
            buffer_bytes: 4 << 20,
            scratch_bytes: 256 << 20,
            merge_fan_in: 16,
        }
    }
}
impl SortLimits {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(size_of::<Record>()..=1 << 30).contains(&self.buffer_bytes) {
            return Err("sort buffer must fit one record and be at most 1 GiB".into());
        }
        if !(2..=64).contains(&self.merge_fan_in) || self.scratch_bytes == 0 {
            return Err("sort fan-in must be 2..64 and scratch budget positive".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct SortStats {
    pub initial_runs: u64,
    pub merge_passes: u32,
    pub max_open_runs: usize,
    pub peak_live_runs: usize,
    pub run_buffer_bytes: usize,
    pub peak_scratch_bytes: u64,
    pub scratch_bytes_written: u64,
}

fn check(control: &mut Control<'_>) -> Result<()> {
    if !control.check() {
        return Err(format!("graph-pack sort stopped: {}", control.stopped.unwrap()).into());
    }
    Ok(())
}
fn location(dir: &Path, pass: u32, ordinal: u64) -> PathBuf {
    dir.join(format!("run-{pass}-{ordinal}"))
}
fn seed(identity: u64, pass: u32, ordinal: u64) -> u64 {
    checksum::update(
        checksum::update(identity, &pass.to_le_bytes()),
        &ordinal.to_le_bytes(),
    )
}
fn bytes(record: Record) -> [u8; 50] {
    let mut bytes = [0; 50];
    bytes[..49].copy_from_slice(&record.key);
    bytes[49] = record.value as u8;
    bytes
}
struct RunWriter {
    file: BufWriter<File>,
    seed: u64,
    crc: u64,
    count: u64,
    previous: Option<crate::format::DiskKey>,
}
impl RunWriter {
    fn new(path: PathBuf, seed: u64, scratch: &mut Scratch) -> Result<Self> {
        let mut file = BufWriter::with_capacity(
            8192,
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?,
        );
        scratch.reserve(HEADER)?;
        file.write_all(&[0; 32])?;
        Ok(Self {
            file,
            seed,
            crc: seed,
            count: 0,
            previous: None,
        })
    }
    fn push(&mut self, record: Record, scratch: &mut Scratch) -> Result<()> {
        if self.previous.is_some_and(|p| p >= record.key) {
            return Err("sort run contains duplicate or unordered graph keys".into());
        }
        scratch.reserve(ROW)?;
        let bytes = bytes(record);
        self.file.write_all(&bytes)?;
        self.crc = checksum::update(self.crc, &bytes);
        self.previous = Some(record.key);
        self.count = self
            .count
            .checked_add(1)
            .ok_or("sort record count overflow")?;
        Ok(())
    }
    fn finish(mut self, scratch: &mut Scratch) -> Result<u64> {
        if self.count == 0 {
            return Err("empty sort run".into());
        }
        self.file.flush()?;
        let mut header = [0; 32];
        header[..8].copy_from_slice(b"R818SR01");
        header[8..16].copy_from_slice(&self.count.to_le_bytes());
        header[16..24].copy_from_slice(&self.crc.to_le_bytes());
        let crc = checksum::update(self.seed, &header[..24]);
        header[24..].copy_from_slice(&crc.to_le_bytes());
        scratch.rewrite(HEADER)?;
        self.file.get_mut().seek(SeekFrom::Start(0))?;
        self.file.get_mut().write_all(&header)?;
        if u128::from(self.file.get_ref().metadata()?.len())
            != u128::from(HEADER) + u128::from(ROW) * u128::from(self.count)
        {
            return Err("sort run write length mismatch".into());
        }
        Ok(self.count)
    }
}
struct RunReader {
    file: BufReader<File>,
    crc: u64,
    expected: u64,
    remaining: u64,
    count: u64,
    previous: Option<crate::format::DiskKey>,
}
impl RunReader {
    fn open(path: &Path, seed: u64) -> Result<Self> {
        let mut file = BufReader::with_capacity(8192, File::open(path)?);
        let actual = file.get_ref().metadata()?.len();
        let mut header = [0; 32];
        file.read_exact(&mut header)?;
        let count = u64::from_le_bytes(header[8..16].try_into()?);
        if &header[..8] != b"R818SR01"
            || count == 0
            || checksum::update(seed, &header[..24]) != u64::from_le_bytes(header[24..].try_into()?)
            || u128::from(actual) != u128::from(HEADER) + u128::from(ROW) * u128::from(count)
        {
            return Err("invalid sort run header, context, or length".into());
        }
        Ok(Self {
            file,
            crc: seed,
            expected: u64::from_le_bytes(header[16..24].try_into()?),
            remaining: count,
            count,
            previous: None,
        })
    }
    fn next(&mut self) -> Result<Option<Record>> {
        if self.remaining == 0 {
            if self.crc != self.expected {
                return Err("sort run checksum mismatch".into());
            }
            return Ok(None);
        }
        let mut bytes = [0; 50];
        self.file.read_exact(&mut bytes)?;
        let record = Record {
            key: bytes[..49].try_into()?,
            value: bytes[49] as i8,
        };
        score(decode_key(&record.key)?, record.value)?;
        if self.previous.is_some_and(|p| p >= record.key) {
            return Err("sort run contains duplicate or unordered graph keys".into());
        }
        self.previous = Some(record.key);
        self.remaining -= 1;
        self.crc = checksum::update(self.crc, &bytes);
        Ok(Some(record))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Run {
    count: u64,
    pass: u32,
    ordinal: u64,
}
pub(crate) struct Sorter {
    dir: PathBuf,
    identity: u64,
    limits: SortLimits,
    buffer: Vec<Record>,
    capacity: usize,
    runs: u64,
    count: u64,
    levels: Vec<Vec<Run>>,
    next_ordinal: u64,
    live: usize,
    peak_live: usize,
    max_open: usize,
}
impl Sorter {
    pub fn new(dir: &Path, identity: u64, limits: SortLimits) -> Result<Self> {
        limits.validate()?;
        let capacity = limits.buffer_bytes / size_of::<Record>();
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(capacity)?;
        Ok(Self {
            dir: dir.into(),
            identity,
            limits,
            buffer,
            capacity,
            runs: 0,
            count: 0,
            levels: Vec::new(),
            next_ordinal: 0,
            live: 0,
            peak_live: 0,
            max_open: 1,
        })
    }
    pub fn push(
        &mut self,
        record: Record,
        control: &mut Control<'_>,
        scratch: &mut Scratch,
    ) -> Result<()> {
        check(control)?;
        self.buffer.push(record);
        self.count = self
            .count
            .checked_add(1)
            .ok_or("sort record count overflow")?;
        if self.buffer.len() == self.capacity {
            self.spill(control, scratch)?;
        }
        Ok(())
    }
    fn spill(&mut self, control: &mut Control<'_>, scratch: &mut Scratch) -> Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        check(control)?;
        self.buffer.sort_unstable_by_key(|r| r.key);
        let ordinal = self.ordinal()?;
        let mut run = RunWriter::new(
            location(&self.dir, 0, ordinal),
            seed(self.identity, 0, ordinal),
            scratch,
        )?;
        self.created();
        for &record in &self.buffer {
            check(control)?;
            run.push(record, scratch)?;
        }
        let count = run.finish(scratch)?;
        self.runs += 1;
        self.buffer.clear();
        // Base-fan-in carries bound live files and descriptor memory even when
        // a solve contains far more initial runs than fit in memory.
        let mut run = Run {
            count,
            pass: 0,
            ordinal,
        };
        loop {
            let level = run.pass as usize;
            if level >= 64 {
                return Err("sort run count exceeds its 64-bit coverage bound".into());
            }
            while self.levels.len() <= level {
                self.levels.push(Vec::new());
            }
            self.levels[level].push(run);
            if self.levels[level].len() < self.limits.merge_fan_in {
                break;
            }
            let inputs = std::mem::take(&mut self.levels[level]);
            run = self.merge(&inputs, control, scratch)?;
        }
        Ok(())
    }
    fn ordinal(&mut self) -> Result<u64> {
        let ordinal = self.next_ordinal;
        self.next_ordinal = ordinal.checked_add(1).ok_or("sort file ordinal overflow")?;
        Ok(ordinal)
    }
    fn created(&mut self) {
        self.live += 1;
        self.peak_live = self.peak_live.max(self.live);
    }
    fn merge(
        &mut self,
        inputs: &[Run],
        control: &mut Control<'_>,
        scratch: &mut Scratch,
    ) -> Result<Run> {
        check(control)?;
        let pass = inputs
            .iter()
            .map(|r| r.pass)
            .max()
            .ok_or("empty sort merge")?
            .checked_add(1)
            .ok_or("sort pass overflow")?;
        let ordinal = self.ordinal()?;
        let mut readers = Vec::new();
        let mut heap = BinaryHeap::new();
        let mut count = 0u64;
        for input in inputs {
            check(control)?;
            let mut reader = RunReader::open(
                &location(&self.dir, input.pass, input.ordinal),
                seed(self.identity, input.pass, input.ordinal),
            )?;
            if reader.count != input.count {
                return Err("sort input coverage mismatch".into());
            }
            count = count
                .checked_add(reader.count)
                .ok_or("sort merged count overflow")?;
            heap.push(Reverse((
                reader.next()?.ok_or("empty sort input")?,
                readers.len(),
            )));
            readers.push(reader);
        }
        self.max_open = self.max_open.max(readers.len());
        let mut output = RunWriter::new(
            location(&self.dir, pass, ordinal),
            seed(self.identity, pass, ordinal),
            scratch,
        )?;
        self.created();
        while let Some(Reverse((record, index))) = heap.pop() {
            check(control)?;
            output.push(record, scratch)?;
            if let Some(next) = readers[index].next()? {
                heap.push(Reverse((next, index)));
            }
        }
        if output.finish(scratch)? != count {
            return Err("sort merge lost records".into());
        }
        drop(readers);
        for input in inputs {
            scratch.remove(&location(&self.dir, input.pass, input.ordinal))?;
            self.live -= 1;
        }
        Ok(Run {
            count,
            pass,
            ordinal,
        })
    }
    pub fn finish(mut self, control: &mut Control<'_>, scratch: &mut Scratch) -> Result<Sorted> {
        self.spill(control, scratch)?;
        if self.runs == 0 {
            return Err("cannot export an empty solved prefix".into());
        }
        let initial_runs = self.runs;
        let run_buffer_bytes = self.buffer.capacity() * size_of::<Record>();
        drop(std::mem::take(&mut self.buffer));
        let mut pending = BinaryHeap::new();
        for level in &mut self.levels {
            for run in level.drain(..) {
                pending.push(Reverse(run));
            }
        }
        while pending.len() > 1 {
            let mut inputs = Vec::new();
            for _ in 0..self.limits.merge_fan_in {
                if let Some(Reverse(run)) = pending.pop() {
                    inputs.push(run);
                } else {
                    break;
                }
            }
            pending.push(Reverse(self.merge(&inputs, control, scratch)?));
        }
        let run = pending.pop().ok_or("missing final sort run")?.0;
        if run.count != self.count || self.live != 1 {
            return Err("sort final coverage mismatch".into());
        }
        Ok(Sorted {
            path: location(&self.dir, run.pass, run.ordinal),
            seed: seed(self.identity, run.pass, run.ordinal),
            count: self.count,
            stats: SortStats {
                initial_runs,
                merge_passes: run.pass,
                max_open_runs: self.max_open,
                peak_live_runs: self.peak_live,
                run_buffer_bytes,
                peak_scratch_bytes: 0,
                scratch_bytes_written: 0,
            },
        })
    }
}
pub(crate) struct Sorted {
    path: PathBuf,
    seed: u64,
    count: u64,
    pub stats: SortStats,
}
impl Sorted {
    pub fn stream(
        &self,
        control: &mut Control<'_>,
        scratch: &mut Scratch,
        mut write: impl FnMut(Record, &mut Scratch) -> Result<()>,
    ) -> Result<()> {
        let mut reader = RunReader::open(&self.path, self.seed)?;
        if reader.count != self.count {
            return Err("sort final coverage mismatch".into());
        }
        while let Some(record) = reader.next()? {
            check(control)?;
            write(record, scratch)?;
        }
        drop(reader);
        check(control)?;
        scratch.remove(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        WorkLimits,
        format::Config,
        format::key,
        pack::{PackWriter, Temporary},
    };
    use shark_engine::topology::{Graph, capture::Normalization};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn rows() -> Vec<Record> {
        let mut rows = Vec::new();
        for a in 0..=7 {
            for b in 0..=7 {
                for c in 0..=7 {
                    for d in 0..=7 {
                        let n = a + b + c + d;
                        if n > 25 {
                            continue;
                        }
                        let mut ground = [0; 25];
                        let mut cursor = 0;
                        for (count, degree) in [(a, 1), (b, 2), (c, 3), (d, 4)] {
                            for _ in 0..count {
                                ground[cursor] = degree;
                                cursor += 1;
                            }
                        }
                        let graph = Graph::new(n, [0; 25], ground)
                            .unwrap()
                            .canonicalize(256)
                            .key;
                        rows.push(Record {
                            key: key(graph),
                            value: (n % 2) as i8,
                        });
                    }
                }
            }
        }
        rows.sort_unstable();
        rows.dedup();
        rows
    }
    fn limits() -> WorkLimits {
        WorkLimits {
            time: None,
            ..WorkLimits::default()
        }
    }
    fn sort_limits() -> SortLimits {
        SortLimits {
            buffer_bytes: 50,
            scratch_bytes: 8 << 20,
            merge_fan_in: 2,
        }
    }

    #[test]
    fn online_merges_bound_live_files_while_preserving_all_records() {
        let dir = Temporary::new(&std::env::temp_dir()).unwrap();
        let expected = rows().into_iter().take(1000).collect::<Vec<_>>();
        let limits = limits();
        let mut control = Control::new(&limits);
        let mut scratch = Scratch::new(8 << 20);
        let mut sorter = Sorter::new(&dir.0, 818, sort_limits()).unwrap();
        let mut maximum = 0;
        for &row in expected.iter().rev() {
            sorter.push(row, &mut control, &mut scratch).unwrap();
            maximum = maximum.max(std::fs::read_dir(&dir.0).unwrap().count());
        }
        let sorted = sorter.finish(&mut control, &mut scratch).unwrap();
        assert_eq!(sorted.stats.initial_runs, 1000);
        assert_eq!(sorted.stats.max_open_runs, 2);
        assert!(maximum < 20);
        assert!(sorted.stats.peak_live_runs < 20);
        assert!(sorted.stats.merge_passes >= 9);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        let mut actual = Vec::new();
        sorted
            .stream(&mut control, &mut scratch, |row, _| {
                actual.push(row);
                Ok(())
            })
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn corrupt_runs_and_wrong_contexts_cannot_publish_even_if_scores_remain_valid() {
        let dir = Temporary::new(&std::env::temp_dir()).unwrap();
        let limits = limits();
        let mut control = Control::new(&limits);
        let mut scratch = Scratch::new(8 << 20);
        let mut sorter = Sorter::new(
            &dir.0,
            818,
            SortLimits {
                buffer_bytes: 1000,
                ..sort_limits()
            },
        )
        .unwrap();
        for row in rows().into_iter().take(4) {
            sorter.push(row, &mut control, &mut scratch).unwrap();
        }
        let sorted = sorter.finish(&mut control, &mut scratch).unwrap();
        let original = std::fs::read(&sorted.path).unwrap();
        assert!(RunReader::open(&sorted.path, sorted.seed ^ 1).is_err());
        for offset in [0, 8, 16, 24] {
            let mut damaged = original.clone();
            damaged[offset] ^= 1;
            std::fs::write(&sorted.path, &damaged).unwrap();
            assert!(RunReader::open(&sorted.path, sorted.seed).is_err());
        }
        std::fs::write(&sorted.path, &original[..original.len() - 1]).unwrap();
        assert!(RunReader::open(&sorted.path, sorted.seed).is_err());
        let mut damaged = original;
        let last = damaged.len() - 1;
        damaged[last] = (-(damaged[last] as i8)) as u8;
        // Ensure a real byte change while preserving coin parity and score range.
        if damaged[last] == 0 {
            damaged[last] = 2;
        }
        std::fs::write(&sorted.path, &damaged).unwrap();
        let path = dir.0.join("published");
        std::fs::write(&path, b"prior").unwrap();
        let root = Graph::new(0, [0; 25], [0; 25]).unwrap();
        let config = Config::new(root, Normalization::None, 256).unwrap();
        let mut writer = PackWriter::new(&path, config, 1, &mut scratch).unwrap();
        assert!(
            sorted
                .stream(&mut control, &mut scratch, |row, scratch| writer
                    .push(row, scratch))
                .is_err()
        );
        drop(writer);
        assert_eq!(std::fs::read(path).unwrap(), b"prior");
    }

    #[test]
    fn duplicate_graph_keys_are_rejected_across_separate_runs() {
        let dir = Temporary::new(&std::env::temp_dir()).unwrap();
        let limits = limits();
        let mut control = Control::new(&limits);
        let mut scratch = Scratch::new(8 << 20);
        let row = rows()[0];
        let mut sorter = Sorter::new(&dir.0, 818, sort_limits()).unwrap();
        sorter.push(row, &mut control, &mut scratch).unwrap();
        assert!(
            sorter
                .push(row, &mut control, &mut scratch)
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }

    #[test]
    fn cancellation_after_sorting_and_before_publication_preserves_the_prior_artifact() {
        let dir = Temporary::new(&std::env::temp_dir()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = WorkLimits {
            cancel: Some(cancel.clone()),
            ..limits()
        };
        let mut control = Control::new(&limits);
        let mut scratch = Scratch::new(8 << 20);
        let mut sorter = Sorter::new(&dir.0, 818, sort_limits()).unwrap();
        let row = rows()[0];
        sorter.push(row, &mut control, &mut scratch).unwrap();
        let sorted = sorter.finish(&mut control, &mut scratch).unwrap();
        let path = dir.0.join("published");
        std::fs::write(&path, b"prior").unwrap();
        let config = Config::new(
            decode_key(&row.key).unwrap().graph().unwrap(),
            Normalization::None,
            256,
        )
        .unwrap();
        let mut writer = PackWriter::new(&path, config, 1, &mut scratch).unwrap();
        sorted
            .stream(&mut control, &mut scratch, |row, scratch| {
                writer.push(row, scratch)
            })
            .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(
            writer
                .finish(1, &mut control, std::time::Instant::now(), &mut scratch)
                .is_err()
        );
        assert_eq!(std::fs::read(path).unwrap(), b"prior");
    }
}
