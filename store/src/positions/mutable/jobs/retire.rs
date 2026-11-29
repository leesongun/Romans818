use super::*;
use crate::positions::jobs::{
    RetireOptions, RetireReport,
    ingest::Receipt,
    retire::{Binding, RetirementSource, retire_files},
};

impl RetirementSource for ShardedPositionStore {
    fn retirement_branches(&self) -> u64 {
        self.config.graph.branches
    }
    fn retirement_cache(&self) -> usize {
        self.limits.each()
    }
    fn protect_retirement_paths(&self, paths: [&Path; 3]) -> Result<()> {
        let source = self.root.canonicalize()?;
        if paths.iter().any(|p| p.starts_with(&source)) {
            return Err("worker retirement cannot remove files inside the native source".into());
        }
        Ok(())
    }
    fn require_retirement(&self, binding: &Binding) -> Result<()> {
        let h = binding.template();
        let (p, e, _) = self.metadata()?;
        e.require(&self.config, &p, h.epoch)?;
        if h.config != self.config || p.phase == Phase::Census {
            return Err("native retirement source identity or phase disagrees".into());
        }
        match binding {
            Binding::Job { job, result } => {
                if !result.matches_job(job) {
                    return Err("native retirement result does not match its job".into());
                }
                let saved = self
                    .receipt_bytes(&job.receipt_key())?
                    .ok_or("native job has no ingestion receipt")?;
                if Receipt::decode(&saved, job, result)?.position != job.states {
                    return Err("native job ingestion is incomplete; keeping artifacts".into());
                }
                Ok(())
            }
            Binding::Bundle(h) if self.volume_cursor(h)? == h.jobs => Ok(()),
            Binding::Bundle(_) => {
                Err("native volume ingestion is incomplete; keeping artifacts".into())
            }
        }
    }
}
impl ShardedPositionStore {
    /// Retire a fully ingested portable task/result pair. The caller owns
    /// quiescent files outside the source directory and excludes other users.
    /// Source receipts and the current epoch are rechecked on every retry.
    pub fn retire_job(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        options: RetireOptions,
    ) -> Result<RetireReport> {
        self.retire_transport(input.as_ref(), result.as_ref(), options, false)
    }
    /// Retire a fully ingested packed volume and its result database using the
    /// shared durable marker and interrupted-unlink recovery protocol.
    pub fn retire_bundle(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        options: RetireOptions,
    ) -> Result<RetireReport> {
        self.retire_transport(input.as_ref(), result.as_ref(), options, true)
    }
    fn retire_transport(
        &self,
        input: &Path,
        result: &Path,
        options: RetireOptions,
        packed: bool,
    ) -> Result<RetireReport> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "native retirement operation lock poisoned")?;
        retire_files(self, input, result, options, packed)
    }
}
