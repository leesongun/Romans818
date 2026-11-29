use super::receipt::ReceiptStep;
use super::*;
use crate::positions::jobs::{
    bundle::{Bundle, BundleHeader},
    bundle_ingest,
    bundle_results::Results,
    codec::{Header, Input, Kind},
    ingest::Receipt,
};
use shark_engine::checksum;

const VOLUMES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("r818_mutable_bundle_ingest_v1");

#[derive(Debug)]
pub struct MutableJobIngestReport {
    pub status: MutableStatus,
    pub total: u64,
    pub prior_applied: u64,
    pub position: u64,
    pub applied: u64,
    pub work: u64,
    pub transitions: u64,
    pub applied_shards: u64,
    pub committed_source_rows: u64,
    pub stopped: Stop,
    pub elapsed: Duration,
}
impl MutableJobIngestReport {
    pub fn complete(&self) -> bool {
        self.position == self.total
    }
}
#[derive(Debug)]
pub struct MutableBundleIngestReport {
    pub status: MutableStatus,
    pub complete: bool,
    pub jobs: u64,
    pub completed_jobs: u64,
    pub prior_jobs: u64,
    pub applied: u64,
    pub work: u64,
    pub transitions: u64,
    pub applied_shards: u64,
    pub stopped: Stop,
    pub elapsed: Duration,
}

#[derive(Default)]
struct Ingested {
    applied_shards: u64,
    committed: u64,
}

impl ShardedPositionStore {
    fn check_job(&self, job: &Header, result: &Header) -> Result<()> {
        let (p, epoch, _) = self.metadata()?;
        epoch.require(&self.config, &p, job.epoch)?;
        if job.config != self.config || !result.matches_job(job) {
            return Err("worker task/result does not match native source".into());
        }
        Ok(())
    }
    fn saved_receipt(&self, job: &Header, result: &Header) -> Result<(Option<Vec<u8>>, Receipt)> {
        let bytes = self.receipt_bytes(&job.receipt_key())?;
        let receipt = bytes
            .as_ref()
            .map(|b| Receipt::decode(b, job, result))
            .transpose()?
            .unwrap_or_else(|| Receipt::new(job, result));
        Ok((bytes, receipt))
    }
    fn resume_ingestion(
        &self,
        limits: &MutableLimits,
        control: &mut Control<'_>,
        applied: &mut u64,
        committed: &mut u64,
    ) -> Result<bool> {
        if self.metadata()?.2.is_none() {
            return Ok(true);
        }
        match self.apply(control, limits.apply_shards, applied)? {
            Some(rows) => {
                *committed += rows;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn ingest_inputs(
        &self,
        mut job: Input,
        mut result: Input,
        limits: &MutableLimits,
        control: &mut Control<'_>,
        preflight: bool,
        tally: &mut Ingested,
    ) -> Result<(u64, u64)> {
        let Ingested {
            applied_shards,
            committed,
        } = tally;
        self.check_job(&job.header, &result.header)?;
        if job.header.states > limits.work.states {
            return Err("native ingestion task exceeds its state cap".into());
        }
        if preflight {
            job.verify(control)?;
            result.verify(control)?;
        }
        let prior = self.saved_receipt(&job.header, &result.header)?.1.position;
        while control.check() {
            if !self.resume_ingestion(limits, control, applied_shards, committed)? {
                break;
            }
            self.check_job(&job.header, &result.header)?;
            let (before_receipt, mut receipt) = self.saved_receipt(&job.header, &result.header)?;
            if receipt.position == job.header.states {
                break;
            }
            let (before, epoch, pending) = self.metadata()?;
            if pending.is_some() || before.phase != Phase::Solve {
                return Err("native ingestion requires a clean unsolved source prefix".into());
            }
            let mut after = before.clone();
            let mut changes = super::super::journal::Changes::new();
            let mut bytes = 258u64 + ReceiptStep::BYTES as u64;
            let mut rows = 0usize;
            job.seek(receipt.position)?;
            result.seek(receipt.position)?;
            while rows < limits.work.batch_states && receipt.position < job.header.states {
                if !control.graph() {
                    break;
                }
                let rank = job.rank()?;
                let value = result.value()?;
                let row = job.header.row(&rank, Some(value))?;
                let expected = self
                    .next(&after)?
                    .ok_or("native task extends beyond source rows")?;
                if expected.cursor() != row.cursor()
                    || expected.drawn != row.drawn
                    || expected.value.is_some() && !epoch.active
                {
                    return Err("native worker task is out of source order or differs from its representative".into());
                }
                let cut_start = control.transitions;
                for _ in row.canonical.key.graph()?.moves() {
                    if !control.action() {
                        break;
                    }
                }
                if !control.check() {
                    break;
                }
                let id = self.layout.part(row.bucket);
                let key = self.layout.key(row.bucket, row.rank);
                let extra = 14 + key.len() as u64 + if changes.contains_key(&id) { 0 } else { 79 };
                if bytes + extra > limits.journal_bytes {
                    control.stopped = Some(Stop::IoBudget);
                    break;
                }
                let cuts = control.transitions - cut_start;
                receipt.transitions = receipt
                    .transitions
                    .checked_add(cuts)
                    .ok_or("native worker transition overflow")?;
                if receipt.transitions > result.header.transitions {
                    return Err("native worker transition count is false".into());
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
                        "native worker payload changed or final cuts/checksums are false".into(),
                    );
                }
                bytes += extra;
                changes.entry(id).or_default().insert(
                    key.clone(),
                    Change {
                        key,
                        before: Some(*expected.encoded.last().unwrap()),
                        after: value as u8,
                    },
                );
                after.cursor = Some(row.cursor());
                after.solved = after
                    .solved
                    .checked_add(1)
                    .ok_or("native solved count overflow")?;
                after.transitions = after
                    .transitions
                    .checked_add(u128::from(cuts))
                    .ok_or("native action counter overflow")?;
                if after.solved > after.states {
                    return Err("native worker exceeds source census".into());
                }
                rows += 1;
            }
            if rows == 0 {
                break;
            }
            if after.solved == after.states {
                if receipt.position != job.header.states || self.next(&after)?.is_some() {
                    return Err("native worker/source final coverage differs".into());
                }
                let mut e = epoch.clone();
                e.begin_verify(&mut after);
            }
            self.prepare_receipt(
                &before,
                &after,
                changes,
                limits.journal_bytes,
                Some(ReceiptStep {
                    key: job.header.receipt_key(),
                    before: before_receipt,
                    after: receipt.encode(&job.header, &result.header),
                }),
            )?;
            // A complete prefix is durable even when a later row met a quota;
            // its redo and receipt publish together on this or the next call.
        }
        let position = self.saved_receipt(&job.header, &result.header)?.1.position;
        Ok((prior, position))
    }
    fn ingestion_limits(limits: &MutableLimits) -> Result<()> {
        if !(1..=4096).contains(&limits.work.batch_states)
            || !(250..=MAX_JOURNAL).contains(&limits.journal_bytes)
        {
            return Err("invalid native ingestion batch/journal limits".into());
        }
        Ok(())
    }
    /// Ingest a portable task through the same cross-file redo protocol used by
    /// native solving. Source progress and replay receipts publish atomically.
    pub fn ingest_job(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        limits: MutableLimits,
    ) -> Result<MutableJobIngestReport> {
        Self::ingestion_limits(&limits)?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let started = Instant::now();
        let mut control = Control::new(&limits.work);
        let job = Input::open(input.as_ref(), Kind::Job, self.config.graph.branches)?;
        let result = Input::open(result.as_ref(), Kind::Result, self.config.graph.branches)?;
        let total = job.header.states;
        let mut tally = Ingested::default();
        let (prior, position) =
            self.ingest_inputs(job, result, &limits, &mut control, true, &mut tally)?;
        Ok(MutableJobIngestReport {
            status: self.status()?,
            total,
            prior_applied: prior,
            position,
            applied: position - prior,
            work: control.work,
            transitions: control.transitions,
            applied_shards: tally.applied_shards,
            committed_source_rows: tally.committed,
            stopped: if position == total {
                Stop::Complete
            } else {
                control.stopped.unwrap_or(Stop::WorkBudget)
            },
            elapsed: started.elapsed(),
        })
    }
    pub(super) fn volume_cursor(&self, h: &BundleHeader) -> Result<u64> {
        let tx = self.db.begin_read()?;
        let key = bundle_ingest::key(h);
        match tx.open_table(VOLUMES) {
            Ok(t) => t
                .get(key.as_slice())?
                .map(|v| bundle_ingest::decode(v.value(), h))
                .transpose()
                .map(|n| n.unwrap_or(0)),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
            Err(e) => Err(e.into()),
        }
    }
    /// Resume packed-volume consumption without rescanning committed task
    /// prefixes. Existing independent packed workers need no format conversion.
    pub fn ingest_bundle(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        limits: MutableLimits,
    ) -> Result<MutableBundleIngestReport> {
        Self::ingestion_limits(&limits)?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let started = Instant::now();
        let mut control = Control::new(&limits.work);
        if !control.check() {
            return Err("native bundle ingestion cancelled or out of time".into());
        }
        let mut bundle = Bundle::open(input.as_ref(), self.config.graph.branches)?;
        let h = bundle.header.clone();
        let (p, e, _) = self.metadata()?;
        e.require(&self.config, &p, h.template.epoch)?;
        if h.template.config != self.config || h.states > limits.work.states {
            return Err("native volume identity/state cap mismatch".into());
        }
        bundle.verify_index(&mut control)?;
        let results = Results::open(result.as_ref(), &h, self.limits.each(), false)?;
        let ready = results.progress(&h)?.next;
        let mut next = self.volume_cursor(&h)?;
        let prior_jobs = next;
        if next > ready {
            return Err("native result container lost ingested tasks".into());
        }
        let mut tally = Ingested::default();
        while next < ready && control.check() {
            let job = bundle.job(next)?;
            let values = results.input(&job.header)?;
            let total = job.header.states;
            let (_, position) =
                self.ingest_inputs(job, values, &limits, &mut control, false, &mut tally)?;
            if position != total {
                break;
            }
            let mut tx = self.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            {
                let meta = tx.open_table(META)?;
                let p = Progress::decode(meta.get(1)?.ok_or("missing native checkpoint")?.value())?;
                Epoch::read(&meta)?.require(&self.config, &p, h.template.epoch)?;
                let mut table = tx.open_table(VOLUMES)?;
                let key = bundle_ingest::key(&h);
                let current = table
                    .get(key.as_slice())?
                    .map(|v| bundle_ingest::decode(v.value(), &h))
                    .transpose()?
                    .unwrap_or(0);
                if current != next {
                    return Err("native ingestion volume cursor changed".into());
                }
                next += 1;
                let mut bytes = h.encode().to_vec();
                bytes.extend(next.to_le_bytes());
                table.insert(key.as_slice(), bytes.as_slice())?;
            }
            tx.commit()?;
        }
        Ok(MutableBundleIngestReport {
            status: self.status()?,
            complete: next == h.jobs,
            jobs: h.jobs,
            completed_jobs: next,
            prior_jobs,
            applied: tally.committed,
            work: control.work,
            transitions: control.transitions,
            applied_shards: tally.applied_shards,
            stopped: if next == h.jobs {
                Stop::Complete
            } else {
                control.stopped.unwrap_or(Stop::PhaseBoundary)
            },
            elapsed: started.elapsed(),
        })
    }
}
