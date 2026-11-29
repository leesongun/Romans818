use super::{bundle::*, bundle_results::*, *};
use redb::{Durability, ReadableTable, TableDefinition};
use std::{path::Path, time::Instant};

const CURSORS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("r818_bundle_ingest_v1");
pub(in crate::positions) fn key(h: &BundleHeader) -> [u8; 32] {
    let mut k = [0; 32];
    k[..8].copy_from_slice(&h.template.epoch.to_le_bytes());
    k[8..24].copy_from_slice(&h.template.generation);
    k[24..].copy_from_slice(&h.first.to_le_bytes());
    k
}
pub(in crate::positions) fn decode(b: &[u8], h: &BundleHeader) -> Result<u64> {
    if b.len() != 264 || b[..256] != h.encode() {
        return Err("ingestion volume cursor has wrong input binding".into());
    }
    let n = u64::from_le_bytes(b[256..].try_into()?);
    if n > h.jobs {
        return Err("ingestion volume cursor exceeds its job count".into());
    }
    Ok(n)
}
#[derive(Debug)]
pub struct BundleIngestReport {
    pub status: Status,
    pub complete: bool,
    pub stopped: Stop,
    pub jobs: u64,
    pub completed_jobs: u64,
    pub prior_jobs: u64,
    pub applied: u64,
    pub work: u64,
    pub transitions: u64,
    pub commits: u64,
    pub elapsed: Duration,
}
impl PositionStore {
    pub(super) fn bundle_cursor(&self, h: &BundleHeader) -> Result<u64> {
        let tx = self.db.begin_read()?;
        let k = key(h);
        match tx.open_table(CURSORS) {
            Ok(t) => t
                .get(k.as_slice())?
                .map(|v| decode(v.value(), h))
                .transpose()
                .map(|n| n.unwrap_or(0)),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
            Err(e) => Err(e.into()),
        }
    }
    /// Consume only durable completed result tasks. Already applied tasks are
    /// skipped by the volume cursor; current-task CRCs resume from its receipt.
    /// Input volumes and result containers must remain immutable during use.
    pub fn ingest_bundle(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        limits: WorkLimits,
    ) -> Result<BundleIngestReport> {
        if !(1..=4096).contains(&limits.batch_states) {
            return Err("ingestion batch must be 1..4096".into());
        }
        let started = Instant::now();
        let mut control = Control::new(&limits);
        checked(&mut control)?;
        let mut bundle = Bundle::open(input.as_ref(), self.config.graph.branches)?;
        let h = bundle.header.clone();
        {
            let tx = self.db.begin_read()?;
            let meta = tx.open_table(META)?;
            let p = Progress::decode(meta.get(1)?.ok_or("missing source checkpoint")?.value())?;
            Epoch::read(&meta)?.require(&self.config, &p, h.template.epoch)?;
        }
        if h.template.config != self.config {
            return Err("packed input does not match source identity".into());
        }
        if h.states > limits.states {
            return Err("ingestion volume exceeds its state cap".into());
        }
        bundle.verify_index(&mut control)?;
        let results = Results::open(result.as_ref(), &h, self.cache_bytes, false)?;
        let ready = results.progress(&h)?.next;
        let mut next = self.bundle_cursor(&h)?;
        let prior_jobs = next;
        if next > ready {
            return Err("result container lost already ingested tasks".into());
        }
        let (mut applied, mut commits) = (0, 0);
        while next < ready && control.check() {
            let job = bundle.job(next)?;
            let values = results.input(&job.header)?;
            let r = self.ingest_inputs(job, values, &limits, &mut control, false)?;
            applied += r.applied;
            commits += r.commits;
            if !r.complete() {
                break;
            }
            let mut tx = self.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            {
                let meta = tx.open_table(META)?;
                let p = Progress::decode(meta.get(1)?.ok_or("missing source checkpoint")?.value())?;
                Epoch::read(&meta)?.require(&self.config, &p, h.template.epoch)?;
                let mut table = tx.open_table(CURSORS)?;
                let k = key(&h);
                let current = table
                    .get(k.as_slice())?
                    .map(|v| decode(v.value(), &h))
                    .transpose()?
                    .unwrap_or(0);
                if current < next {
                    return Err("ingestion volume cursor moved backwards".into());
                }
                next = (next + 1).max(current);
                let mut b = h.encode().to_vec();
                b.extend(next.to_le_bytes());
                table.insert(k.as_slice(), b.as_slice())?;
            }
            tx.commit()?;
            commits += 1;
        }
        let complete = next == h.jobs;
        let status = self.status()?;
        Ok(BundleIngestReport {
            status,
            complete,
            stopped: if complete {
                Stop::Complete
            } else {
                control.stopped.unwrap_or(Stop::PhaseBoundary)
            },
            jobs: h.jobs,
            completed_jobs: next,
            prior_jobs,
            applied,
            work: control.work,
            transitions: control.transitions,
            commits,
            elapsed: started.elapsed(),
        })
    }
}
