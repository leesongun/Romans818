use super::{bundle::*, codec::*, *};
use crate::pack::{Temporary, parent};
use shark_engine::checksum;
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct BundleExportOptions {
    pub jobs: JobExportOptions,
    pub volume_bytes: u64,
    pub index_scratch_bytes: u64,
}
impl Default for BundleExportOptions {
    fn default() -> Self {
        Self {
            jobs: Default::default(),
            volume_bytes: 256 << 20,
            index_scratch_bytes: 64 << 20,
        }
    }
}
#[derive(Clone, Debug)]
pub struct BundleExportReport {
    pub jobs: JobExportReport,
    pub volumes: u64,
    pub max_volume_bytes: u64,
    pub peak_index_scratch_bytes: u64,
}
#[derive(Clone)]
pub(super) struct Task {
    pub header: Header,
    pub start: u64,
    pub crc: u64,
}
pub(super) struct Volume {
    pub header: BundleHeader,
    pub file: BufWriter<File>,
    pub index: BufWriter<File>,
    pub index_path: PathBuf,
    pub task: Option<Task>,
    pub used: u64,
    pub max_task: u64,
}
impl Volume {
    fn new(
        root: &Path,
        number: u64,
        template: &Header,
        first: u64,
        budget: &mut Budget,
    ) -> Result<Self> {
        budget.reserve(HEADER as u64)?;
        let mut file = BufWriter::new(new_file(&root.join(format!("{number:016x}.r818jobs")))?);
        file.write_all(&[0; HEADER])?;
        let index_path = root.join("index.pending");
        let index = BufWriter::new(new_file(&index_path)?);
        let mut header = BundleHeader {
            template: template.clone(),
            first,
            jobs: 0,
            states: 0,
            index: 0,
            bytes: 0,
            index_crc: 0,
        };
        header.index_crc = header.seed();
        Ok(Self {
            header,
            file,
            index,
            index_path,
            task: None,
            used: HEADER as u64,
            max_task: 0,
        })
    }
    pub fn begin(
        &mut self,
        mut header: Header,
        prefix: u16,
        ordinal: u64,
        budget: &mut Budget,
    ) -> Result<()> {
        budget.reserve(HEADER as u64 + INDEX)?;
        header.prefix = prefix;
        header.ordinal = ordinal;
        let start = self.file.stream_position()?;
        self.file.write_all(&[0; HEADER])?;
        let crc = header.seed();
        self.task = Some(Task { header, start, crc });
        self.used += HEADER as u64 + INDEX;
        Ok(())
    }
    pub fn push(&mut self, bytes: &[u8], budget: &mut Budget) -> Result<()> {
        budget.reserve(bytes.len() as u64)?;
        let task = self.task.as_mut().ok_or("missing packed task")?;
        self.file.write_all(bytes)?;
        task.crc = checksum::update(task.crc, bytes);
        task.header.states += 1;
        self.used += bytes.len() as u64;
        Ok(())
    }
    pub fn finish_task(&mut self) -> Result<()> {
        let Some(mut task) = self.task.take() else {
            return Ok(());
        };
        if task.header.states == 0 {
            return Err("empty packed task".into());
        }
        task.header.payload_crc = task.crc;
        let end = self.file.stream_position()?;
        self.file.seek(SeekFrom::Start(task.start))?;
        self.file.write_all(&task.header.encode())?;
        self.file.seek(SeekFrom::Start(end))?;
        let row = self
            .header
            .index_row(self.header.jobs, task.start, &task.header)?;
        self.index.write_all(&row)?;
        self.header.index_crc = checksum::update(self.header.index_crc, &row);
        self.header.jobs += 1;
        self.header.states += task.header.states;
        self.max_task = self.max_task.max(task.header.states);
        Ok(())
    }
    fn finish(mut self, control: &mut Control<'_>) -> Result<(u64, u64, u64)> {
        self.finish_task()?;
        self.header.index = self.file.stream_position()?;
        self.header.bytes = self.used;
        self.index.flush()?;
        drop(self.index);
        let mut index = BufReader::new(File::open(&self.index_path)?);
        let mut buffer = [0; 65536];
        loop {
            checked(control)?;
            let n = index.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            self.file.write_all(&buffer[..n])?;
        }
        if self.file.stream_position()? != self.used {
            return Err("packed volume byte count disagrees".into());
        }
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.header.encode())?;
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        drop(self.file);
        drop(index);
        fs::remove_file(&self.index_path)?;
        Ok((self.used, self.max_task, self.header.jobs * INDEX))
    }
}
impl PositionStore {
    /// Directly stream a layer into bounded immutable input volumes. No
    /// per-task files, all-task vector, or whole-layer sort is created.
    pub fn export_job_bundles(
        &self,
        path: impl AsRef<Path>,
        options: BundleExportOptions,
    ) -> Result<BundleExportReport> {
        let o = &options.jobs;
        if o.partition_bits > 16
            || o.partition_bits > self.config.hash_bits
            || o.task_states == 0
            || o.max_tasks == 0
            || options.volume_bytes < (HEADER as u64 * 2 + INDEX)
            || options.volume_bytes > 1 << 40
            || options.index_scratch_bytes < INDEX
        {
            return Err("invalid packed job routing, task, volume or index-scratch cap".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&o.work);
        checked(&mut control)?;
        let path = path.as_ref();
        if path.try_exists()? {
            return Err("job output directory already exists".into());
        }
        let tx = self.db.begin_read()?;
        let meta = tx.open_table(META)?;
        let p = Progress::decode(meta.get(1)?.ok_or("missing position checkpoint")?.value())?;
        let epoch = Epoch::read(&meta)?;
        epoch.validate(&self.config, &p)?;
        if p.phase != Phase::Solve {
            return Err("packed job export requires the solve phase".into());
        }
        let states = tx.open_multimap_table(STATES)?;
        let first = index::next(&states, &self.config, &p)?.ok_or("no unsolved layer remains")?;
        let layer = first.bucket[0];
        let temporary = Temporary::new(parent(path))?;
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let generation = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ^ (u128::from(std::process::id()) << 96)
            ^ u128::from(SERIAL.fetch_add(1, Ordering::Relaxed)))
        .to_le_bytes();
        let template = Header {
            epoch: epoch.number,
            kind: Kind::Job,
            config: self.config.clone(),
            generation,
            layer,
            bits: o.partition_bits,
            prefix: 0,
            states: 0,
            ordinal: 0,
            payload_crc: 0,
            job_header_crc: 0,
            job_payload_crc: 0,
            transitions: 0,
        };
        let mut budget = Budget::new(o.artifact_bytes);
        let mut listing = BufWriter::new(new_file(&temporary.0.join("volumes.txt"))?);
        let mut volume: Option<Volume> = None;
        let (mut total, mut jobs, mut volumes, mut maximum, mut max_bytes, mut peak_index) =
            (0, 0, 0, 0, 0, 0);
        let stop = [layer + 1];
        for entry in states.range::<&[u8]>(first.bucket.as_slice()..stop.as_slice())? {
            let (bucket, values) = entry?;
            let bucket: [u8; 9] = bucket.value().try_into()?;
            for value in values {
                let value = value?;
                let rank = self.config.rank(bucket, value.value())?;
                if bucket == first.bucket && rank < first.rank {
                    continue;
                }
                if total >= o.work.states {
                    return Err("packed package exceeds its state cap".into());
                }
                if !control.graph() {
                    checked(&mut control)?;
                }
                let row = self.config.decode_row(bucket, value.value())?;
                if row.value.is_some() && !epoch.active {
                    return Err("solved row after the solve cursor".into());
                }
                crate::pack::normal_form(&self.config.graph, row.canonical.key)?;
                let prefix = crate::pack::partition(
                    u64::from_be_bytes(bucket[1..].try_into()?),
                    self.config.hash_bits,
                    o.partition_bits,
                );
                let bytes = &row.encoded[..row.encoded.len() - 1];
                if let Some(v) = &mut volume {
                    if v.task.as_ref().is_some_and(|t| {
                        t.header.prefix != prefix || t.header.states == o.task_states
                    }) {
                        v.finish_task()?;
                    }
                }
                let rotate = volume.as_ref().is_some_and(|v| {
                    let overhead = if v.task.is_none() {
                        HEADER as u64 + INDEX
                    } else {
                        0
                    };
                    v.used
                        .checked_add(overhead + bytes.len() as u64)
                        .is_none_or(|n| n > options.volume_bytes)
                        || (v.task.is_none()
                            && (v.header.jobs + 1) * INDEX > options.index_scratch_bytes)
                });
                if rotate {
                    let (b, m, i) = volume.take().unwrap().finish(&mut control)?;
                    max_bytes = max_bytes.max(b);
                    maximum = maximum.max(m);
                    peak_index = peak_index.max(i);
                }
                if volume.is_none() {
                    let relative = format!("{volumes:016x}.r818jobs");
                    budget.reserve(relative.len() as u64 + 1)?;
                    writeln!(listing, "{relative}")?;
                    volume = Some(Volume::new(
                        &temporary.0,
                        volumes,
                        &template,
                        jobs,
                        &mut budget,
                    )?);
                    volumes += 1;
                }
                let v = volume.as_mut().unwrap();
                if v.task.is_none() {
                    if jobs == o.max_tasks {
                        return Err("packed package exceeds its task cap".into());
                    }
                    if v.used + HEADER as u64 + INDEX + bytes.len() as u64 > options.volume_bytes {
                        return Err("packed volume cannot hold one row".into());
                    }
                    v.begin(template.clone(), prefix, jobs, &mut budget)?;
                    jobs += 1;
                }
                v.push(bytes, &mut budget)?;
                total += 1;
            }
        }
        if let Some(v) = volume {
            let (b, m, i) = v.finish(&mut control)?;
            max_bytes = max_bytes.max(b);
            maximum = maximum.max(m);
            peak_index = peak_index.max(i);
        }
        listing.flush()?;
        listing.get_ref().sync_all()?;
        drop(listing);
        let generation = generation
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let manifest = format!(
            "{{\"backend\":\"position-job-bundles-v1\",\"solve_epoch\":\"{}\",\"generation\":\"{generation}\",\"layer\":{layer},\"partition_bits\":{},\"states\":\"{total}\",\"jobs\":\"{jobs}\",\"volumes\":\"{volumes}\",\"max_job_states\":\"{maximum}\",\"order\":\"volumes.txt\",\"volume_bytes\":{},\"input_max_remaining\":{}}}\n",
            epoch.number,
            o.partition_bits,
            options.volume_bytes,
            if layer == 0 {
                "null".into()
            } else {
                (layer - 1).to_string()
            }
        );
        budget.reserve(manifest.len() as u64)?;
        let mut f = new_file(&temporary.0.join("manifest.json"))?;
        f.write_all(manifest.as_bytes())?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        File::open(&temporary.0)?.sync_all()?;
        drop(states);
        drop(meta);
        drop(tx);
        checked(&mut control)?;
        if path.try_exists()? {
            return Err("job output appeared before publication".into());
        }
        fs::rename(&temporary.0, path)?;
        #[cfg(unix)]
        File::open(parent(path))?.sync_all()?;
        Ok(BundleExportReport {
            jobs: JobExportReport {
                solve_epoch: epoch.number,
                layer,
                states: total,
                jobs,
                max_job_states: maximum,
                file_bytes: budget.bytes,
                elapsed: started.elapsed(),
            },
            volumes,
            max_volume_bytes: max_bytes,
            peak_index_scratch_bytes: peak_index,
        })
    }
}
