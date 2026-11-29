use super::{codec::*, *};
use redb::{Durability, ReadableTable, TableDefinition};
use shark_engine::checksum;
use std::{path::Path, time::Instant};

const RECEIPTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_position_jobs_v1");
pub(in crate::positions) struct Receipt {
    pub position: u64,
    pub transitions: u64,
    pub job_crc: u64,
    pub result_crc: u64,
}
impl Receipt {
    pub fn new(job: &Header, result: &Header) -> Self {
        Self {
            position: 0,
            transitions: 0,
            job_crc: job.seed(),
            result_crc: result.seed(),
        }
    }
    pub fn decode(bytes: &[u8], job: &Header, result: &Header) -> Result<Self> {
        if bytes.len() != 544 || bytes[..256] != job.encode() || bytes[256..512] != result.encode()
        {
            return Err("worker receipt conflicts with this job/result".into());
        }
        let field = |i| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let r = Self {
            position: field(512),
            transitions: field(520),
            job_crc: field(528),
            result_crc: field(536),
        };
        if r.position > job.states
            || r.transitions > result.transitions
            || u128::from(r.transitions) > u128::from(r.position) * u128::from(job.layer)
            || (r.position == job.states
                && (r.transitions != result.transitions
                    || r.job_crc != job.payload_crc
                    || r.result_crc != result.payload_crc))
        {
            return Err("invalid worker receipt progress".into());
        }
        Ok(r)
    }
    pub fn encode(&self, job: &Header, result: &Header) -> Vec<u8> {
        let mut bytes = job.encode().to_vec();
        bytes.extend(result.encode());
        for value in [
            self.position,
            self.transitions,
            self.job_crc,
            self.result_crc,
        ] {
            bytes.extend(value.to_le_bytes());
        }
        bytes
    }
}

impl PositionStore {
    pub(super) fn require_ingested_job(&self, job: &Header, result: &Header) -> Result<()> {
        if !result.matches_job(job) {
            return Err("retirement result does not match its job".into());
        }
        let tx = self.db.begin_read()?;
        let table = tx.open_table(RECEIPTS)?;
        let key = job.receipt_key();
        let saved = table
            .get(key.as_slice())?
            .ok_or("job has no ingestion receipt")?;
        if Receipt::decode(saved.value(), job, result)?.position != job.states {
            return Err("job ingestion is incomplete; artifacts must be retained".into());
        }
        Ok(())
    }
    /// Apply a job in source order. Complete rows, source cursor/counters and
    /// its replay receipt commit together. Independent verification still
    /// gates exact lookup and full publication.
    pub fn ingest_job(
        &self,
        job: impl AsRef<Path>,
        result: impl AsRef<Path>,
        limits: WorkLimits,
    ) -> Result<JobIngestReport> {
        if !(1..=4096).contains(&limits.batch_states) {
            return Err("job ingestion batch must be 1..4096".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&limits);
        checked(&mut control)?;
        let job = Input::open(job.as_ref(), Kind::Job, self.config.graph.branches)?;
        let result = Input::open(result.as_ref(), Kind::Result, self.config.graph.branches)?;
        let mut report = self.ingest_inputs(job, result, &limits, &mut control, true)?;
        report.elapsed = started.elapsed();
        Ok(report)
    }
    pub(super) fn ingest_inputs(
        &self,
        mut job: Input,
        mut result: Input,
        limits: &WorkLimits,
        control: &mut Control<'_>,
        preflight: bool,
    ) -> Result<JobIngestReport> {
        let started = Instant::now();
        let work_before = control.work;
        let cuts_before = control.transitions;
        {
            let tx = self.db.begin_read()?;
            let meta = tx.open_table(META)?;
            let p = Progress::decode(meta.get(1)?.ok_or("missing position checkpoint")?.value())?;
            Epoch::read(&meta)?.require(&self.config, &p, job.header.epoch)?;
        }
        if job.header.config != self.config || !result.header.matches_job(&job.header) {
            return Err("worker job/result does not match the mutable source".into());
        }
        if job.header.states > limits.states {
            return Err("job ingestion exceeds its state cap".into());
        }
        // Standalone files preflight whole payloads. Packed tasks instead
        // resume the durable CRCs directly; their committed prefixes and
        // immutable containers are retained rather than rescanned each step.
        if preflight {
            job.verify(control)?;
            result.verify(control)?;
        }
        let key = job.header.receipt_key();
        let prior_applied = {
            let tx = self.db.begin_read()?;
            let meta = tx.open_table(META)?;
            let p = Progress::decode(meta.get(1)?.ok_or("missing position checkpoint")?.value())?;
            Epoch::read(&meta)?.require(&self.config, &p, job.header.epoch)?;
            match tx.open_table(RECEIPTS) {
                Ok(table) => table
                    .get(key.as_slice())?
                    .map(|v| Receipt::decode(v.value(), &job.header, &result.header))
                    .transpose()?
                    .map_or(0, |r| r.position),
                Err(redb::TableError::TableDoesNotExist(_)) => 0,
                Err(e) => return Err(e.into()),
            }
        };
        let mut position = prior_applied;
        let mut applied = 0;
        let mut commits = 0;
        while position < job.header.states && control.check() {
            let mut tx = self.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            let mut closed = 0;
            {
                let mut metadata = tx.open_table(META)?;
                let mut p = Progress::decode(
                    metadata
                        .get(1)?
                        .ok_or("missing position checkpoint")?
                        .value(),
                )?;
                let mut epoch = Epoch::read(&metadata)?;
                epoch.require(&self.config, &p, job.header.epoch)?;
                let mut receipts = tx.open_table(RECEIPTS)?;
                let mut receipt = receipts
                    .get(key.as_slice())?
                    .map(|v| Receipt::decode(v.value(), &job.header, &result.header))
                    .transpose()?
                    .unwrap_or_else(|| Receipt::new(&job.header, &result.header));
                position = receipt.position;
                if position < job.header.states && p.phase != Phase::Solve {
                    return Err("worker result requires the source solve phase; job is stale or census is unfinished".into());
                }
                job.seek(position)?;
                result.seek(position)?;
                let mut states = tx.open_multimap_table(STATES)?;
                while closed < limits.batch_states && receipt.position < job.header.states {
                    if !control.graph() {
                        break;
                    }
                    let rank = job.rank()?;
                    let value = result.value()?;
                    let row = job.header.row(&rank, Some(value))?;
                    let expected = index::next(&states, &self.config, &p)?
                        .ok_or("worker job extends beyond the source cursor")?;
                    if expected.cursor() != row.cursor()
                        || expected.drawn != row.drawn
                        || (expected.value.is_some() && !epoch.active)
                    {
                        return Err("worker result is out of order or does not match the next unsolved source row".into());
                    }
                    let before = control.transitions;
                    for _ in row.canonical.key.graph()?.moves() {
                        if !control.action() {
                            break;
                        }
                    }
                    if !control.check() {
                        break;
                    }
                    receipt.transitions = receipt
                        .transitions
                        .checked_add(control.transitions - before)
                        .ok_or("worker transition count overflow")?;
                    if receipt.transitions > result.header.transitions {
                        return Err("worker transition count is false".into());
                    }
                    receipt.job_crc = checksum::update(receipt.job_crc, &rank);
                    receipt.result_crc = checksum::update(receipt.result_crc, &[value as u8]);
                    receipt.position += 1;
                    if receipt.position == job.header.states
                        && (receipt.job_crc != job.header.payload_crc
                            || receipt.result_crc != result.header.payload_crc
                            || receipt.transitions != result.header.transitions)
                    {
                        return Err(
                            "worker job/result changed or has a false final transition count"
                                .into(),
                        );
                    }
                    if !states.remove(expected.bucket.as_slice(), expected.encoded.as_slice())? {
                        return Err("worker source row disappeared".into());
                    }
                    states.insert(row.bucket.as_slice(), row.encoded.as_slice())?;
                    p.cursor = Some(row.cursor());
                    p.solved = p
                        .solved
                        .checked_add(1)
                        .ok_or("worker solved count overflow")?;
                    p.transitions = p
                        .transitions
                        .checked_add(u128::from(control.transitions - before))
                        .ok_or("worker source transition count overflow")?;
                    if p.solved == p.states {
                        if receipt.position != job.header.states
                            || index::next(&states, &self.config, &p)?.is_some()
                        {
                            return Err("worker source coverage counters disagree".into());
                        }
                        epoch.begin_verify(&mut p);
                    } else if p.solved > p.states {
                        return Err("worker solved count exceeds census".into());
                    }
                    closed += 1;
                }
                if closed != 0 {
                    metadata.insert(1, p.encode().as_slice())?;
                    epoch.store(&mut metadata)?;
                    receipts.insert(
                        key.as_slice(),
                        receipt.encode(&job.header, &result.header).as_slice(),
                    )?;
                    position = receipt.position;
                }
            }
            if closed == 0 {
                tx.abort()?;
            } else {
                tx.commit()?;
                commits += 1;
                applied += closed as u64;
            }
            if !control.check() {
                break;
            }
        }
        let complete = position == job.header.states;
        let status = self.status()?;
        if status.solve_epoch != job.header.epoch {
            return Err("source solve epoch changed during ingestion".into());
        }
        Ok(JobIngestReport {
            status,
            total: job.header.states,
            prior_applied,
            applied,
            position,
            work: control.work - work_before,
            commits,
            transitions: control.transitions - cuts_before,
            stopped: if complete {
                Stop::Complete
            } else {
                control.stopped.unwrap_or(Stop::WorkBudget)
            },
            elapsed: started.elapsed(),
        })
    }
}
