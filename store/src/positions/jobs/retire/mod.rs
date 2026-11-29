//! Retire consumed transport files, never the census, scores, receipts or
//! immutable dependencies. Independent source verification remains mandatory.
mod codec;
use super::{bundle::*, bundle_results::Results, codec::*, *};
pub(in crate::positions) use codec::Binding;
use codec::{Fingerprint, Marker};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

#[derive(Clone, Debug)]
pub struct RetireOptions {
    /// At most two unlinks per call. Zero durably prepares a resumable marker.
    pub max_files: u8,
    /// Inspect eligibility and logical bytes without publishing a marker or
    /// removing files. Opening an unclean database may perform its recovery.
    pub dry_run: bool,
    pub time: Option<Duration>,
    pub cancel: Option<Arc<AtomicBool>>,
}
impl Default for RetireOptions {
    fn default() -> Self {
        Self {
            max_files: 2,
            dry_run: false,
            time: Some(Duration::from_secs(2)),
            cancel: None,
        }
    }
}
#[derive(Debug)]
pub struct RetireReport {
    pub solve_epoch: u64,
    pub layer: u8,
    pub states: u64,
    pub complete: bool,
    pub dry_run: bool,
    pub marker_saved: bool,
    pub removed_files: u8,
    /// Logical lengths, not allocated blocks or space guaranteed to be freed.
    pub removed_bytes: u64,
    pub remaining_files: u8,
    pub remaining_bytes: u64,
    pub stopped: Stop,
    pub elapsed: Duration,
}

fn target(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or("retirement artifact needs a file name")?;
    let parent = crate::pack::parent(path).canonicalize()?;
    let resolved = parent.join(name);
    // Do not follow even a dangling leaf symlink. Canonical parents let a
    // resumed command name an already removed artifact without resolving it.
    Fingerprint::read(&resolved)?;
    Ok(resolved)
}
fn marker_path(input: &Path) -> Result<PathBuf> {
    let mut name = input
        .file_name()
        .ok_or("missing retirement input name")?
        .to_os_string();
    name.push(".retired");
    Ok(input.with_file_name(name))
}
fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(crate::pack::parent(path))?.sync_all()?;
    Ok(())
}

/// The caller holds its source operation gate throughout retirement. Receipts
/// remain authoritative on every retry, including after both files are gone.
pub(in crate::positions) trait RetirementSource {
    fn retirement_branches(&self) -> u64;
    fn retirement_cache(&self) -> usize;
    fn require_retirement(&self, binding: &Binding) -> Result<()>;
    fn protect_retirement_paths(&self, paths: [&Path; 3]) -> Result<()>;
}

impl PositionStore {
    /// Remove a fully ingested individual job/result pair. The caller owns
    /// quiescent immutable files and must exclude other workers/rewriters.
    /// A durable path/header/file-bound marker precedes deletion; retries also
    /// recheck the source's complete ingestion receipt and current solve epoch.
    pub fn retire_job(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        options: RetireOptions,
    ) -> Result<RetireReport> {
        self.retire(input.as_ref(), result.as_ref(), options, false)
    }
    /// Packed counterpart of `retire_job`. A complete durable volume ingestion
    /// cursor binds the full input header; neither task payloads nor already
    /// consumed result chunks need to be rescanned. Markers are not proofs.
    pub fn retire_bundle(
        &self,
        input: impl AsRef<Path>,
        result: impl AsRef<Path>,
        options: RetireOptions,
    ) -> Result<RetireReport> {
        self.retire(input.as_ref(), result.as_ref(), options, true)
    }
    fn retire(
        &self,
        input: &Path,
        result: &Path,
        options: RetireOptions,
        packed: bool,
    ) -> Result<RetireReport> {
        let _guard = self
            .publication
            .lock()
            .map_err(|_| "source operation lock poisoned")?;
        retire_files(self, input, result, options, packed)
    }
}
impl RetirementSource for PositionStore {
    fn retirement_branches(&self) -> u64 {
        self.config.graph.branches
    }
    fn retirement_cache(&self) -> usize {
        self.cache_bytes
    }
    fn protect_retirement_paths(&self, paths: [&Path; 3]) -> Result<()> {
        let source = self.path.canonicalize()?;
        if paths.iter().any(|p| *p == source) {
            return Err("retirement paths must be distinct from the source".into());
        }
        Ok(())
    }
    fn require_retirement(&self, binding: &Binding) -> Result<()> {
        let h = binding.template();
        {
            let tx = self.db.begin_read()?;
            let meta = tx.open_table(META)?;
            let p = Progress::decode(meta.get(1)?.ok_or("missing source checkpoint")?.value())?;
            Epoch::read(&meta)?.require(&self.config, &p, h.epoch)?;
            if h.config != self.config || p.phase == Phase::Census {
                return Err("retirement source identity or phase disagrees".into());
            }
        }
        match binding {
            Binding::Job { job, result } => self.require_ingested_job(job, result),
            Binding::Bundle(h) if self.bundle_cursor(h)? == h.jobs => Ok(()),
            Binding::Bundle(_) => {
                Err("volume ingestion is incomplete; artifacts must be retained".into())
            }
        }
    }
}
pub(in crate::positions) fn retire_files(
    source: &impl RetirementSource,
    input: &Path,
    result: &Path,
    options: RetireOptions,
    packed: bool,
) -> Result<RetireReport> {
    if options.max_files > 2 {
        return Err("retirement max_files must be 0..2".into());
    }
    let started = Instant::now();
    let limits = WorkLimits {
        time: options.time,
        cancel: options.cancel,
        ..Default::default()
    };
    let mut control = Control::new(&limits);
    checked(&mut control)?;
    let input = target(input)?;
    let result = target(result)?;
    let marker = marker_path(&input)?;
    if input == result || result == marker {
        return Err("retirement paths must be distinct from the source and marker".into());
    }
    source.protect_retirement_paths([&input, &result, &marker])?;
    let saved = Fingerprint::read(&marker)?.is_some();
    let record = if saved {
        let record = Marker::read(&marker, source.retirement_branches())?;
        if record.input != input || record.result != result || record.binding.packed() != packed {
            return Err("retirement marker belongs to different paths or layout".into());
        }
        record
    } else {
        let binding = if packed {
            let book = Bundle::open(&input, source.retirement_branches())?;
            let h = book.header;
            source.require_retirement(&Binding::Bundle(h.clone()))?;
            let results = Results::open(&result, &h, source.retirement_cache(), false)?;
            if results.progress(&h)?.next != h.jobs {
                return Err("worker result volume is incomplete; keeping artifacts".into());
            }
            drop(results);
            Binding::Bundle(h)
        } else {
            let job = Input::open(&input, Kind::Job, source.retirement_branches())?.header;
            let result = Input::open(&result, Kind::Result, source.retirement_branches())?.header;
            let binding = Binding::Job { job, result };
            source.require_retirement(&binding)?;
            binding
        };
        Marker {
            binding,
            input: input.clone(),
            result: result.clone(),
            input_file: Fingerprint::read(&input)?.ok_or("missing retirement input")?,
            result_file: Fingerprint::read(&result)?.ok_or("missing retirement result")?,
        }
    };
    source.require_retirement(&record.binding)?;
    // Check BOTH before either unlink. A changed survivor is never removed
    // merely because a previous call has already retired the other file.
    let input_exists = record.input_file.require(&input)?;
    let result_exists = record.result_file.require(&result)?;
    if !saved && (!input_exists || !result_exists) {
        return Err("missing artifact without a durable retirement marker".into());
    }
    let remaining_bytes = u64::from(input_exists)
        .checked_mul(record.input_file.bytes)
        .and_then(|a| a.checked_add(u64::from(result_exists) * record.result_file.bytes))
        .ok_or("retirement byte count overflow")?;
    let mut report = RetireReport {
        solve_epoch: record.binding.template().epoch,
        layer: record.binding.template().layer,
        states: record.binding.states(),
        complete: !input_exists && !result_exists,
        dry_run: options.dry_run,
        marker_saved: saved,
        removed_files: 0,
        removed_bytes: 0,
        remaining_files: u8::from(input_exists) + u8::from(result_exists),
        remaining_bytes,
        stopped: Stop::Complete,
        elapsed: Duration::ZERO,
    };
    if options.dry_run {
        report.elapsed = started.elapsed();
        return Ok(report);
    }
    checked(&mut control)?;
    if !saved {
        let temporary = crate::pack::Temporary::new(crate::pack::parent(&marker))?;
        let staged = temporary.0.join("retirement");
        let mut file = new_file(&staged)?;
        file.write_all(&record.encode()?)?;
        file.sync_all()?;
        drop(file);
        if marker.try_exists()? {
            return Err("retirement marker appeared during preparation".into());
        }
        fs::rename(&staged, &marker)?;
        sync_parent(&marker)?;
        report.marker_saved = true;
    }
    // Even an existing marker might have been observed before its parent's
    // sync in an interrupted call. Make it durable before the first unlink.
    sync_parent(&marker)?;
    for (path, fingerprint) in [(&result, record.result_file), (&input, record.input_file)] {
        if !fingerprint.require(path)? {
            // Retrying after an interrupted unlink must finish its sync.
            sync_parent(path)?;
            continue;
        }
        if !control.check() {
            report.stopped = control.stopped.unwrap();
            break;
        }
        if report.removed_files == options.max_files {
            report.stopped = Stop::IoBudget;
            break;
        }
        fs::remove_file(path)?;
        sync_parent(path)?;
        report.removed_files += 1;
        report.removed_bytes += fingerprint.bytes;
        report.remaining_files -= 1;
        report.remaining_bytes -= fingerprint.bytes;
    }
    report.complete = report.remaining_files == 0;
    if report.complete {
        report.stopped = Stop::Complete;
    }
    report.elapsed = started.elapsed();
    Ok(report)
}
