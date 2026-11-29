//! Portable layer jobs. Workers need immutable lower shards, not the mutable
//! database. Ordered ingestion and per-job receipts make retries transactional.
pub(in crate::positions) mod bundle;
mod bundle_export;
pub(in crate::positions) mod bundle_ingest;
pub(in crate::positions) mod bundle_results;
mod bundle_worker;
pub(in crate::positions) mod codec;
mod export;
pub(in crate::positions) mod ingest;
pub(in crate::positions) mod prepare;
pub(in crate::positions) mod retire;
mod worker;

use super::{Epoch, Identity, META, PositionStore, STATES, index};
use crate::{Phase, Result, Status, Stop, WorkLimits, format::Progress, solve::Control};
pub use bundle::{BundleInfo, bundle_info};
pub use bundle_export::{BundleExportOptions, BundleExportReport};
pub use bundle_ingest::BundleIngestReport;
pub use bundle_worker::{BundleSolveOptions, BundleSolveReport, solve_bundle};
pub use prepare::{PrepareOptions, PrepareReport};
pub use retire::{RetireOptions, RetireReport};
use std::time::Duration;
pub use worker::solve_job;

fn output_target(path: &std::path::Path) -> Result<std::path::PathBuf> {
    match path.canonicalize() {
        Ok(target) => Ok(target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err("worker output has an unresolved symlink".into());
            }
            Ok(crate::pack::parent(path)
                .canonicalize()?
                .join(path.file_name().ok_or("worker output needs a file name")?))
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Debug)]
pub struct JobExportOptions {
    pub work: WorkLimits,
    pub partition_bits: u8,
    pub task_states: u64,
    pub max_tasks: u64,
    pub artifact_bytes: u64,
}
impl Default for JobExportOptions {
    fn default() -> Self {
        Self {
            work: WorkLimits::default(),
            partition_bits: 4,
            task_states: 100_000,
            max_tasks: 10_000,
            artifact_bytes: 1 << 30,
        }
    }
}
#[derive(Clone, Debug)]
pub struct JobSolveOptions {
    pub work: WorkLimits,
    pub reader: crate::pack::sharded::ShardOpenLimits,
    pub artifact_bytes: u64,
    /// Reuse a previously published closed snapshot, including higher layers.
    /// Evaluation still reads only dependencies below the job's edge layer.
    pub reuse_snapshot: bool,
}
impl Default for JobSolveOptions {
    fn default() -> Self {
        Self {
            work: WorkLimits::default(),
            reader: Default::default(),
            artifact_bytes: 1 << 30,
            reuse_snapshot: false,
        }
    }
}
#[derive(Clone, Debug)]
pub struct JobExportReport {
    pub solve_epoch: u64,
    pub layer: u8,
    pub states: u64,
    pub jobs: u64,
    pub max_job_states: u64,
    pub file_bytes: u64,
    pub elapsed: Duration,
}
#[derive(Clone, Debug)]
pub struct JobSolveReport {
    pub solve_epoch: u64,
    pub layer: u8,
    pub states: u64,
    pub transitions: u64,
    pub file_bytes: u64,
    pub elapsed: Duration,
}
#[derive(Debug)]
pub struct JobIngestReport {
    pub status: Status,
    pub total: u64,
    pub prior_applied: u64,
    pub applied: u64,
    pub position: u64,
    pub work: u64,
    pub commits: u64,
    pub transitions: u64,
    pub stopped: Stop,
    pub elapsed: Duration,
}
impl JobIngestReport {
    pub fn complete(&self) -> bool {
        self.position == self.total
    }
}

fn checked(control: &mut Control<'_>) -> Result<()> {
    if control.check() {
        Ok(())
    } else {
        Err(format!("position job stopped: {}", control.stopped.unwrap()).into())
    }
}
struct Budget {
    bytes: u64,
    limit: u64,
}
impl Budget {
    fn new(limit: u64) -> Self {
        Self { bytes: 0, limit }
    }
    fn reserve(&mut self, count: u64) -> Result<()> {
        let next = self
            .bytes
            .checked_add(count)
            .ok_or("position-job artifact size overflow")?;
        if next > self.limit {
            return Err("position-job artifact budget exceeded".into());
        }
        self.bytes = next;
        Ok(())
    }
}
