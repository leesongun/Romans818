use super::{bundle::*, codec::*, *};
use redb::{Database, Durability, TableDefinition};
use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(in crate::positions) const CHUNK: u64 = 4096;
pub(in crate::positions) const RESULT_META: TableDefinition<u8, &[u8]> =
    TableDefinition::new("r818_worker_meta_v1");
pub(in crate::positions) const TASKS: TableDefinition<u64, &[u8]> =
    TableDefinition::new("r818_worker_tasks_v1");
pub(in crate::positions) const SCORES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("r818_worker_scores_v1");
pub(in crate::positions) fn chunk_key(ordinal: u64, chunk: u64) -> [u8; 16] {
    let mut b = [0; 16];
    b[..8].copy_from_slice(&ordinal.to_be_bytes());
    b[8..].copy_from_slice(&chunk.to_be_bytes());
    b
}

#[derive(Clone, Default)]
pub(in crate::positions) struct WorkerProgress {
    pub next: u64,
    pub completed_states: u64,
    pub transitions: u128,
}
impl WorkerProgress {
    pub fn encode(&self) -> [u8; 48] {
        let mut b = [0; 48];
        b[..8].copy_from_slice(b"R818RP01");
        b[8..16].copy_from_slice(&self.next.to_le_bytes());
        b[16..24].copy_from_slice(&self.completed_states.to_le_bytes());
        b[24..40].copy_from_slice(&self.transitions.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8], h: &BundleHeader) -> Result<Self> {
        if b.len() != 48 || &b[..8] != b"R818RP01" || b[40..].iter().any(|b| *b != 0) {
            return Err("invalid result-container progress".into());
        }
        let p = Self {
            next: u64::from_le_bytes(b[8..16].try_into()?),
            completed_states: u64::from_le_bytes(b[16..24].try_into()?),
            transitions: u128::from_le_bytes(b[24..40].try_into()?),
        };
        if p.next > h.jobs
            || p.completed_states > h.states
            || p.next > p.completed_states
            || (p.next == h.jobs && p.completed_states != h.states)
            || p.transitions > u128::from(h.states) * u128::from(h.template.layer)
        {
            return Err("result-container counters exceed input bounds".into());
        }
        Ok(p)
    }
}
pub(in crate::positions) struct TaskState {
    pub position: u64,
    pub transitions: u64,
    pub job_crc: u64,
    pub result_crc: u64,
    pub previous: Option<crate::format::DiskKey>,
}
impl TaskState {
    pub fn new(job: &Header) -> Self {
        let mut result = job.clone();
        result.kind = Kind::Result;
        result.job_header_crc = job.crc();
        result.job_payload_crc = job.payload_crc;
        Self {
            position: 0,
            transitions: 0,
            job_crc: job.seed(),
            result_crc: result.seed(),
            previous: None,
        }
    }
    pub fn result(&self, job: &Header) -> Header {
        let mut h = job.clone();
        h.kind = Kind::Result;
        h.job_header_crc = job.crc();
        h.job_payload_crc = job.payload_crc;
        h.payload_crc = self.result_crc;
        h.transitions = self.transitions;
        h
    }
    pub fn encode(&self, job: &Header) -> Vec<u8> {
        let mut b = job.encode().to_vec();
        for n in [
            self.position,
            self.transitions,
            self.job_crc,
            self.result_crc,
        ] {
            b.extend(n.to_le_bytes());
        }
        b.extend(self.previous.unwrap_or([0; 49]));
        b.resize(344, 0);
        b
    }
    pub fn decode(b: &[u8], job: &Header) -> Result<Self> {
        if b.len() != 344 || b[..256] != job.encode() || b[337..].iter().any(|b| *b != 0) {
            return Err("result task has wrong identity or encoding".into());
        }
        let n = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let p = Self {
            position: n(256),
            transitions: n(264),
            job_crc: n(272),
            result_crc: n(280),
            previous: if n(256) == 0 {
                None
            } else {
                Some(b[288..337].try_into()?)
            },
        };
        if p.position > job.states
            || u128::from(p.transitions) > u128::from(p.position) * u128::from(job.layer)
            || (job.layer > 0 && p.transitions < p.position)
            || (p.position == job.states && p.job_crc != job.payload_crc)
            || (p.position == 0
                && (b[288..337].iter().any(|b| *b != 0)
                    || p.job_crc != job.seed()
                    || p.result_crc != Self::new(job).result_crc))
        {
            return Err("invalid result task checkpoint".into());
        }
        if let Some(cursor) = p.previous {
            super::super::cursor(&cursor)?;
        }
        Ok(p)
    }
}
pub(in crate::positions) struct Results {
    pub db: Arc<Database>,
    pub path: PathBuf,
}
impl Results {
    pub fn open(path: &Path, h: &BundleHeader, cache: usize, create: bool) -> Result<Self> {
        if !(1 << 20..=1 << 30).contains(&cache) {
            return Err("result cache must be 1..1024 MiB".into());
        }
        let mut builder = Database::builder();
        builder.set_cache_size(cache);
        let db = if create {
            builder.create(path)?
        } else {
            builder.open(path)?
        };
        let expected = [b"R818RJ01".as_slice(), h.encode().as_slice()].concat();
        let exists = {
            let tx = db.begin_read()?;
            tx.list_tables()?.next().is_some()
        };
        if !exists {
            if !create {
                return Err("uninitialized result container".into());
            }
            let mut tx = db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            {
                let mut meta = tx.open_table(RESULT_META)?;
                meta.insert(0, expected.as_slice())?;
                meta.insert(1, WorkerProgress::default().encode().as_slice())?;
                tx.open_table(TASKS)?;
                tx.open_table(SCORES)?;
            }
            tx.commit()?;
            #[cfg(unix)]
            std::fs::File::open(crate::pack::parent(path))?.sync_all()?;
        }
        let store = Self {
            db: Arc::new(db),
            path: path.into(),
        };
        let tx = store.db.begin_read()?;
        let meta = tx.open_table(RESULT_META)?;
        if meta.get(0)?.ok_or("missing result identity")?.value() != expected {
            return Err("result container belongs to another input volume or solve epoch".into());
        }
        WorkerProgress::decode(meta.get(1)?.ok_or("missing result progress")?.value(), h)?;
        tx.open_table(TASKS)?;
        tx.open_table(SCORES)?;
        drop(meta);
        drop(tx);
        Ok(store)
    }
    pub fn progress(&self, h: &BundleHeader) -> Result<WorkerProgress> {
        let tx = self.db.begin_read()?;
        let meta = tx.open_table(RESULT_META)?;
        WorkerProgress::decode(meta.get(1)?.ok_or("missing result progress")?.value(), h)
    }
    pub fn state(&self, job: &Header) -> Result<TaskState> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(TASKS)?;
        t.get(job.ordinal)?
            .map(|v| TaskState::decode(v.value(), job))
            .transpose()
            .map(|v| v.unwrap_or_else(|| TaskState::new(job)))
    }
    pub fn input(&self, job: &Header) -> Result<Input> {
        let tx = self.db.begin_read()?;
        let state = {
            let t = tx.open_table(TASKS)?;
            let data = t.get(job.ordinal)?.ok_or("missing completed result task")?;
            TaskState::decode(data.value(), job)?
        };
        if state.position != job.states {
            return Err("result task is incomplete".into());
        }
        let header = state.result(job);
        Input::reader(
            Box::new(ResultBytes {
                _db: self.db.clone(),
                tx,
                header: header.encode(),
                ordinal: job.ordinal,
                states: job.states,
                position: 0,
                cache: None,
            }),
            Kind::Result,
            job.config.graph.branches,
        )
    }
}
struct ResultBytes {
    _db: Arc<Database>,
    tx: redb::ReadTransaction,
    header: [u8; HEADER],
    ordinal: u64,
    states: u64,
    position: u64,
    cache: Option<(u64, Vec<u8>)>,
}
impl ResultBytes {
    fn read_inner(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let total = HEADER as u64 + self.states;
        let wanted = (buffer.len() as u64).min(total - self.position) as usize;
        let mut done = 0;
        while done < wanted {
            if self.position < HEADER as u64 {
                let n = (HEADER - self.position as usize).min(wanted - done);
                buffer[done..done + n].copy_from_slice(
                    &self.header[self.position as usize..self.position as usize + n],
                );
                self.position += n as u64;
                done += n;
                continue;
            }
            let index = (self.position - HEADER as u64) / CHUNK;
            if self.cache.as_ref().is_none_or(|(i, _)| *i != index) {
                let table = self.tx.open_table(SCORES)?;
                let key = chunk_key(self.ordinal, index);
                let value = table
                    .get(key.as_slice())?
                    .ok_or("missing result score chunk")?;
                if value.value().len() as u64 != (self.states - index * CHUNK).min(CHUNK) {
                    return Err("invalid result chunk length".into());
                }
                let bytes = value.value().to_vec();
                self.cache = Some((index, bytes));
            }
            let bytes = &self.cache.as_ref().unwrap().1;
            let offset = ((self.position - HEADER as u64) % CHUNK) as usize;
            let n = (wanted - done).min(bytes.len() - offset);
            buffer[done..done + n].copy_from_slice(&bytes[offset..offset + n]);
            done += n;
            self.position += n as u64;
        }
        Ok(done)
    }
}
impl Read for ResultBytes {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.read_inner(b)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
}
impl Seek for ResultBytes {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let end = HEADER as u64 + self.states;
        let n = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
            SeekFrom::End(n) => i128::from(end) + i128::from(n),
        };
        if n < 0 || n > i128::from(end) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "result seek outside task",
            ));
        }
        self.position = n as u64;
        Ok(self.position)
    }
}
impl Bytes for ResultBytes {
    fn length(&self) -> Result<u64> {
        Ok(HEADER as u64 + self.states)
    }
}
