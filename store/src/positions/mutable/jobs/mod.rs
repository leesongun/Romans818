mod ingest;
mod receipt;
mod retire;
use super::*;
use crate::positions::jobs::{
    PrepareOptions, PrepareReport,
    prepare::{PreparationSource, prepare_rows},
};
pub(super) use receipt::ReceiptStep;

pub use ingest::{MutableBundleIngestReport, MutableJobIngestReport};

impl ShardedPositionStore {
    /// Prepare bounded, resumable packed volumes directly from native shards.
    pub fn prepare_stream(
        &self,
        path: impl AsRef<Path>,
        options: PrepareOptions,
    ) -> Result<PrepareReport> {
        let path = path.as_ref();
        self.publication_path(path)?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let (source, epoch, pending) = self.metadata()?;
        if pending.is_some() {
            return Err("finish mutable redo before preparing worker inputs".into());
        }
        epoch.validate(&self.config, &source)?;
        prepare_rows(
            PreparationSource {
                config: &self.config,
                progress: &source,
                epoch: &epoch,
                cache: self.limits.each(),
            },
            |p| self.next(p),
            |cursor| self.require_cursor(cursor),
            path,
            options,
        )
    }
}
