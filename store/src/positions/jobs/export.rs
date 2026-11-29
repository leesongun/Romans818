use super::{codec::*, *};
use crate::pack::{Temporary, parent};
use shark_engine::checksum;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

struct Writer {
    file: BufWriter<File>,
    header: Header,
    crc: u64,
}
impl Writer {
    fn new(directory: &Path, header: Header, budget: &mut Budget) -> Result<(Self, String)> {
        let relative = format!("{:04x}/{:016x}.r818job", header.prefix, header.ordinal);
        let path = directory.join(&relative);
        fs::create_dir_all(path.parent().unwrap())?;
        budget.reserve(HEADER as u64)?;
        let mut file = BufWriter::new(new_file(&path)?);
        file.write_all(&[0; HEADER])?;
        let crc = header.seed();
        Ok((Self { file, header, crc }, relative))
    }
    fn push(&mut self, rank: &[u8], budget: &mut Budget) -> Result<()> {
        budget.reserve(rank.len() as u64)?;
        self.file.write_all(rank)?;
        self.crc = checksum::update(self.crc, rank);
        self.header.states += 1;
        Ok(())
    }
    fn finish(mut self) -> Result<u64> {
        if self.header.states == 0 {
            return Err("empty position job".into());
        }
        self.header.payload_crc = self.crc;
        self.file.flush()?;
        finish(self.file.get_mut(), &self.header)?;
        Ok(self.header.states)
    }
}
impl PositionStore {
    /// Export the next unsolved layer as deterministic ordered job files. The
    /// source checkpoint is untouched; results may be computed concurrently.
    pub fn export_jobs(
        &self,
        path: impl AsRef<Path>,
        options: JobExportOptions,
    ) -> Result<JobExportReport> {
        if options.partition_bits > 16
            || options.partition_bits > self.config.hash_bits
            || options.task_states == 0
            || options.max_tasks == 0
            || options.artifact_bytes == 0
        {
            return Err("job bits must fit the source hash (0..16); task and artifact caps must be positive".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&options.work);
        checked(&mut control)?;
        let path = path.as_ref();
        if path.try_exists()? {
            return Err("job output directory already exists".into());
        }
        let tx = self.db.begin_read()?;
        let metadata = tx.open_table(META)?;
        let p = Progress::decode(
            metadata
                .get(1)?
                .ok_or("missing position checkpoint")?
                .value(),
        )?;
        let epoch = Epoch::read(&metadata)?;
        epoch.validate(&self.config, &p)?;
        if p.phase != Phase::Solve {
            return Err("job export requires a finished census and an unsolved layer".into());
        }
        let states = tx.open_multimap_table(STATES)?;
        let first = index::next(&states, &self.config, &p)?
            .ok_or("no unsolved job layer remains; resume source verification")?;
        let layer = first.bucket[0];
        let temporary = Temporary::new(parent(path))?;
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let generation = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ^ (u128::from(std::process::id()) << 96)
            ^ u128::from(SERIAL.fetch_add(1, Ordering::Relaxed)))
        .to_le_bytes();
        let mut budget = Budget::new(options.artifact_bytes);
        let mut listing = BufWriter::new(new_file(&temporary.0.join("jobs.txt"))?);
        let mut writer: Option<Writer> = None;
        let mut total = 0u64;
        let mut jobs = 0u64;
        let mut maximum = 0u64;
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
                if total >= options.work.states {
                    return Err("job package exceeds its state cap".into());
                }
                if !control.graph() {
                    checked(&mut control)?;
                }
                let row = self.config.decode_row(bucket, value.value())?;
                if row.value.is_some() && !epoch.active {
                    return Err("solved row after the source solve cursor".into());
                }
                crate::pack::normal_form(&self.config.graph, row.canonical.key)?;
                let prefix = crate::pack::partition(
                    u64::from_be_bytes(bucket[1..].try_into()?),
                    self.config.hash_bits,
                    options.partition_bits,
                );
                if writer.as_ref().is_some_and(|w| {
                    w.header.prefix != prefix || w.header.states == options.task_states
                }) {
                    maximum = maximum.max(writer.take().unwrap().finish()?);
                }
                if writer.is_none() {
                    if jobs == options.max_tasks {
                        return Err("job package exceeds its task cap".into());
                    }
                    let header = Header {
                        epoch: epoch.number,
                        kind: Kind::Job,
                        config: self.config.clone(),
                        generation,
                        layer,
                        bits: options.partition_bits,
                        prefix,
                        states: 0,
                        ordinal: jobs,
                        payload_crc: 0,
                        job_header_crc: 0,
                        job_payload_crc: 0,
                        transitions: 0,
                    };
                    let (next, relative) = Writer::new(&temporary.0, header, &mut budget)?;
                    budget.reserve(relative.len() as u64 + 1)?;
                    writeln!(listing, "{relative}")?;
                    writer = Some(next);
                    jobs += 1;
                }
                writer
                    .as_mut()
                    .unwrap()
                    .push(&row.encoded[..row.encoded.len() - 1], &mut budget)?;
                total += 1;
            }
        }
        if let Some(writer) = writer {
            maximum = maximum.max(writer.finish()?);
        }
        listing.flush()?;
        listing.get_ref().sync_all()?;
        drop(listing);
        let generation = generation
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let manifest = format!(
            "{{\"backend\":\"position-jobs-v{}\",\"solve_epoch\":\"{}\",\"generation\":\"{generation}\",\"layer\":{layer},\"partition_bits\":{},\"states\":\"{total}\",\"jobs\":\"{jobs}\",\"max_job_states\":\"{maximum}\",\"order\":\"jobs.txt\",\"input_max_remaining\":{}}}\n",
            if epoch.number == 0 { 1 } else { 2 },
            epoch.number,
            options.partition_bits,
            if layer == 0 {
                "null".into()
            } else {
                (layer - 1).to_string()
            }
        );
        budget.reserve(manifest.len() as u64)?;
        let mut manifest_file = new_file(&temporary.0.join("manifest.json"))?;
        manifest_file.write_all(manifest.as_bytes())?;
        manifest_file.sync_all()?;
        drop(manifest_file);
        #[cfg(unix)]
        {
            // Persist each prefix directory as well as its parent entry.
            for entry in fs::read_dir(&temporary.0)? {
                checked(&mut control)?;
                let path = entry?.path();
                if path.is_dir() {
                    File::open(path)?.sync_all()?;
                }
            }
            File::open(&temporary.0)?.sync_all()?;
        }
        drop(states);
        drop(metadata);
        drop(tx);
        checked(&mut control)?;
        if path.try_exists()? {
            return Err("job output directory appeared before publication".into());
        }
        fs::rename(&temporary.0, path)?;
        #[cfg(unix)]
        File::open(parent(path))?.sync_all()?;
        Ok(JobExportReport {
            solve_epoch: epoch.number,
            layer,
            states: total,
            jobs,
            max_job_states: maximum,
            file_bytes: budget.bytes,
            elapsed: started.elapsed(),
        })
    }
}
