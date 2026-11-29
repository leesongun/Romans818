use crate::Result;
use shark_store::{
    MutableLimits, MutableOpenLimits, OpenLimits, Phase, PositionStore, ShardedPositionStore,
    positions::jobs::{
        BundleExportOptions, BundleSolveOptions, JobExportOptions, JobSolveOptions, PrepareOptions,
        PrepareReport, RetireOptions, RetireReport, solve_bundle, solve_job,
    },
};
use std::{path::PathBuf, time::Duration};

const HELP: &str = "Exact graph layer jobs for external worker processes

  shark tablebase build-position-store DATABASE --size 2 --census-only
  shark tablebase prepare-position-jobs DATABASE --output DIRECTORY [budgets]
  shark tablebase solve-position-job JOB --output RESULT [--graph-shards CATALOG] [budgets]
  shark tablebase ingest-position-job DATABASE --job JOB --result RESULT [budgets]
  shark tablebase restart-position-solving DATABASE [--from-verified] [--cache-mb N] [--json]
  shark tablebase prepare-position-bundles DATABASE --output DIRECTORY [budgets]
  shark tablebase prepare-position-stream DATABASE --output DIRECTORY [budgets]
  shark tablebase prepare-mutable-stream SOURCE_DIRECTORY --output DIRECTORY [budgets]
  shark tablebase ingest-mutable-bundle SOURCE_DIRECTORY --job VOLUME --result RESULTS [budgets]
  shark tablebase ingest-mutable-job SOURCE_DIRECTORY --job JOB --result RESULT [budgets]
  shark tablebase solve-position-bundle VOLUME --output RESULTS [--graph-shards CATALOG]
  shark tablebase ingest-position-bundle DATABASE --job VOLUME --result RESULTS [budgets]
  shark tablebase retire-mutable-job SOURCE_DIRECTORY --job JOB --result RESULT [--dry-run]
  shark tablebase retire-mutable-bundle SOURCE_DIRECTORY --job VOLUME --result RESULTS [--dry-run]
  shark tablebase retire-position-job DATABASE --job JOB --result RESULT [--dry-run]
  shark tablebase retire-position-bundle DATABASE --job VOLUME --result RESULTS [--dry-run]

  --task-states N       Records per job (default 100000)
  --max-tasks N         Jobs per prepared layer (default 10000)
  --shard-bits N        Hash-prefix routing, 0..16 (default 4)
  --max-artifact-mb N   Prepared package or result cap (default 1024 MiB)
  --cache-mb N          Source/shared-input cache, 1..1024 MiB (default 16)
  --open-parts N        Worker input handle cap, 1..64 (default 8)
  --open-shards N       Native source handle cap, 1..64 (default 4)
  --shard-mb N          Native source data-file cap (default 1024)
  --control-mb N        Native source control-file cap (default 1024)
  --apply-shards N      Native redo targets this call; 0 prepares only (default 64)
  --journal-mb N        Native redo logical-byte cap, 1..16 MiB (default 16)
  --reuse-snapshot      Permit higher layers in a previously published catalog
  --canonical-branches N  Allowed labeling budget (default 256)
  --max-states N        Selected job/package record cap (default 1000000)
  --max-work N          Graph operations (default 10000)
  --max-transitions N   Computed/accepted cuts (default 500000)
  --batch-states N      Ingestion rows per durable commit, 1..4096 (default 64)
  --time-ms N           Cooperative work cap (default 2000)
  --no-time-limit       Remove time cap; other caps remain
  --json               Machine-readable output
  --from-verified      Retain the committed verifier prefix when restarting
  --bundle-mb N        Packed input volume cap (default 256 MiB)
  --index-scratch-mb N  Per-volume temporary index cap (default 64 MiB)
  --max-result-data-mb N  Packed result key/value cap (default 1024 MiB); pages extra
  --seal-copy-mb N      Index-copy bytes per preparation step (default 16 MiB)
  --bundle-bytes N      Exact packed volume cap, alternative to --bundle-mb
  --seal-copy-bytes N   Exact preparation copy cap, alternative to --seal-copy-mb
  --dry-run            Inspect retirement eligibility/bytes without deleting files
  --max-files N        Retirement unlinks this call, 0..2 (default 2)

Preparation exports the next unsolved layer after a completed census. jobs.txt
lists relative job paths in ingestion order; manifest.json describes the layer.
For layer E>0, first publish source shards with --max-remaining E-1 and give that
catalog to every worker. Layer zero needs no inputs. Workers never open the
mutable database and may finish in any order. Ingest their results in jobs.txt
order; retries resume from transactional receipts. Duplicate results are safe.
After all layers, resume build-position-store to verify the entire recurrence.
Ingestion alone never certifies an exact source value. Prepared directories are
immutable and must not already exist. Partial preparation/worker failure keeps
the prior destination; ingestion retains completed batches. No processes or
full 5x5 job are started implicitly.

Restarting retains census identities and increments a durable solve epoch.
Old scores above its cursor are stale until overwritten, and prior-epoch jobs
are rejected. --from-verified requires the verification phase and retains its
committed successful prefix. This is a metadata operation, not a census or solve.
Resume through bounded build-position-store commands or the local coordinator.
With --reuse-snapshot a worker can use an earlier closed immutable catalog that
also contains its own or higher layers. Only strictly lower child scores are
read; the job's parent score is always recomputed. Configuration must match.

Packed preparation writes bounded volumes and volumes.txt without individual
task files. Packed workers retain a transactional result database, checkpointing
within tasks. Rerun the command after a quota stop. Ingestion resumes task and
volume receipts without rereading the committed prefix. Completed task CRCs and
the final independent verifier gate completion. Keep inputs/results immutable.
The result-data cap bounds key/value bytes; database pages and spare file
capacity are additional. Each result database has its own --cache-mb cache.

prepare-position-stream resumes an owned preparation directory. Rank bytes,
index bytes and current-task CRCs checkpoint without splitting tasks at quota
stops. Only fully synced sealed volumes enter its manifest/listing prefix, so
workers may consume those while later volumes are still being prepared. Layout
settings stay fixed; work/time/state/task/artifact caps may be raised on resume.
Its preparation journal has a separate database cache and extra file capacity.

Retirement removes only fully ingested input/result files owned exclusively by
the caller. Stop other workers using those files first. Source identities,
scores, receipts, preparation journals and immutable dependencies are retained.
A synced .retired marker binds the complete headers, paths and file metadata
before either unlink. Retry the same command after a quota stop or interruption.
Files changed/replaced after marker preparation, symlinks, partial ingestion and
stale epochs are rejected.
Retirement does not verify scores: final independent verification remains required.
Recovery regenerates jobs from the census in a new solve epoch. --max-files 0
prepares the durable marker without unlinking; --dry-run does neither.
";
struct Options {
    native_open: MutableOpenLimits,
    native_limits: MutableLimits,
    command: String,
    input: PathBuf,
    output: Option<PathBuf>,
    job: Option<PathBuf>,
    result: Option<PathBuf>,
    shards: Option<PathBuf>,
    export: JobExportOptions,
    solve: JobSolveOptions,
    json: bool,
    from_verified: bool,
    bundle_bytes: u64,
    index_scratch_bytes: u64,
    result_data_bytes: u64,
    seal_copy_bytes: u64,
    retire: RetireOptions,
}
fn mib(s: &str) -> Result<u64> {
    Ok(s.parse::<u64>()?
        .checked_mul(1 << 20)
        .filter(|n| *n != 0)
        .ok_or("MiB cap must be positive and fit u64 bytes")?)
}
fn parse(args: &[String]) -> Result<Options> {
    if args.iter().any(|v| ["--help", "-h"].contains(&v.as_str())) {
        println!("{HELP}");
        std::process::exit(0);
    }
    let command = args.first().ok_or("missing job command")?.clone();
    let native = [
        "prepare-mutable-stream",
        "ingest-mutable-bundle",
        "ingest-mutable-job",
        "retire-mutable-job",
        "retire-mutable-bundle",
    ]
    .contains(&command.as_str());
    let preparing = [
        "prepare-position-jobs",
        "prepare-position-bundles",
        "prepare-position-stream",
        "prepare-mutable-stream",
    ]
    .contains(&command.as_str());
    let solving = ["solve-position-job", "solve-position-bundle"].contains(&command.as_str());
    let stream = ["prepare-position-stream", "prepare-mutable-stream"].contains(&command.as_str());
    let packed = command.ends_with("bundle") || command.ends_with("bundles") || stream;
    let restarting = command == "restart-position-solving";
    let ingesting = [
        "ingest-position-job",
        "ingest-position-bundle",
        "ingest-mutable-job",
        "ingest-mutable-bundle",
    ]
    .contains(&command.as_str());
    let retiring = [
        "retire-position-job",
        "retire-position-bundle",
        "retire-mutable-job",
        "retire-mutable-bundle",
    ]
    .contains(&command.as_str());
    let mut o = Options {
        native_open: MutableOpenLimits::default(),
        native_limits: MutableLimits::default(),
        command,
        input: PathBuf::new(),
        output: None,
        job: None,
        result: None,
        shards: None,
        export: Default::default(),
        solve: Default::default(),
        json: false,
        from_verified: false,
        bundle_bytes: 256 << 20,
        index_scratch_bytes: 64 << 20,
        result_data_bytes: 1 << 30,
        seal_copy_bytes: 16 << 20,
        retire: Default::default(),
    };
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .map(String::as_str)
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--json" => o.json = true,
            "--output" if preparing || solving => o.output = Some(value()?.into()),
            "--job" if ingesting || retiring => o.job = Some(value()?.into()),
            "--result" if ingesting || retiring => o.result = Some(value()?.into()),
            "--dry-run" if retiring => o.retire.dry_run = true,
            "--max-files" if retiring => o.retire.max_files = value()?.parse()?,
            "--from-verified" if restarting => o.from_verified = true,
            "--graph-shards" if solving => o.shards = Some(value()?.into()),
            "--reuse-snapshot" if solving => o.solve.reuse_snapshot = true,
            "--task-states" if preparing => o.export.task_states = value()?.parse()?,
            "--max-tasks" if preparing => o.export.max_tasks = value()?.parse()?,
            "--shard-bits" if preparing => o.export.partition_bits = value()?.parse()?,
            "--bundle-mb" if preparing && packed => o.bundle_bytes = mib(value()?)?,
            "--bundle-bytes" if preparing && packed => o.bundle_bytes = value()?.parse()?,
            "--index-scratch-mb" if preparing && packed => o.index_scratch_bytes = mib(value()?)?,
            "--max-result-data-mb" if solving && packed => o.result_data_bytes = mib(value()?)?,
            "--seal-copy-mb" if stream => o.seal_copy_bytes = mib(value()?)?,
            "--seal-copy-bytes" if stream => o.seal_copy_bytes = value()?.parse()?,
            "--max-artifact-mb" if preparing || (solving && !packed) => {
                let bytes = mib(value()?)?;
                o.export.artifact_bytes = bytes;
                o.solve.artifact_bytes = bytes;
            }
            "--cache-mb" => {
                let n: usize = value()?.parse()?;
                if !(1..=1024).contains(&n) {
                    return Err("cache must be 1..1024 MiB".into());
                }
                o.solve.reader.cache_bytes = n * (1 << 20);
            }
            "--open-parts" if solving => {
                let n = value()?.parse()?;
                if !(1..=64).contains(&n) {
                    return Err("open parts must be 1..64".into());
                }
                o.solve.reader.open_parts = n;
            }
            "--open-shards" if native => o.native_open.open_shards = value()?.parse()?,
            "--shard-mb" if native => o.native_open.shard_file_bytes = mib(value()?)?,
            "--control-mb" if native => o.native_open.control_file_bytes = mib(value()?)?,
            "--apply-shards" if native && ingesting => {
                o.native_limits.apply_shards = value()?.parse()?
            }
            "--journal-mb" if native && ingesting => o.native_limits.journal_bytes = mib(value()?)?,
            "--canonical-branches" => o.solve.reader.canonical_branches = value()?.parse()?,
            "--max-states" if !restarting && !retiring => {
                o.export.work.states = value()?.parse()?
            }
            "--max-work" if !restarting && !retiring => o.export.work.work = value()?.parse()?,
            "--max-transitions" if !restarting && !retiring => {
                o.export.work.transitions = value()?.parse()?
            }
            "--batch-states" if ingesting || (solving && packed) || stream => {
                o.export.work.batch_states = value()?.parse()?
            }
            "--time-ms" if !restarting => {
                o.export.work.time = Some(Duration::from_millis(value()?.parse()?))
            }
            "--no-time-limit" if !restarting => o.export.work.time = None,
            _ if !arg.starts_with('-') && o.input.as_os_str().is_empty() => o.input = arg.into(),
            _ => return Err(format!("unexpected job argument {arg:?}; use --help").into()),
        }
    }
    if o.input.as_os_str().is_empty()
        || ((preparing || solving) && o.output.is_none())
        || ((ingesting || retiring) && (o.job.is_none() || o.result.is_none()))
    {
        return Err(
            "job command requires an input and --output, or both --job and --result for ingestion"
                .into(),
        );
    }
    o.native_limits.work = o.export.work.clone();
    o.solve.work = o.export.work.clone();
    o.retire.time = o.export.work.time;
    Ok(o)
}
fn preparation_options(o: &Options) -> PrepareOptions {
    PrepareOptions {
        export: BundleExportOptions {
            jobs: o.export.clone(),
            volume_bytes: o.bundle_bytes,
            index_scratch_bytes: o.index_scratch_bytes,
        },
        seal_copy_bytes: o.seal_copy_bytes,
    }
}
fn show_preparation(r: &PrepareReport, json: bool) -> Result<()> {
    if json {
        println!(
            "{{\"backend\":\"position-job-stream-v1\",\"solve_epoch\":\"{}\",\"layer\":{},\"complete\":{},\"checkpoint_retained\":true,\"stop\":\"{}\",\"progressed\":{},\"prepared_states\":\"{}\",\"prior_states\":\"{}\",\"newly_prepared\":\"{}\",\"prepared_jobs\":\"{}\",\"states\":\"{}\",\"jobs\":\"{}\",\"volumes\":\"{}\",\"new_volumes\":\"{}\",\"copied_index_bytes\":\"{}\",\"attempted_work\":\"{}\",\"commits\":\"{}\",\"max_job_states\":\"{}\",\"max_volume_bytes\":{},\"peak_index_scratch_bytes\":{},\"artifact_bound\":{},\"journal_bytes\":{},\"reclaimed_journal_bytes\":{},\"elapsed_seconds\":{}}}",
            r.solve_epoch,
            r.layer,
            r.complete,
            r.stopped,
            r.progressed,
            r.prepared_states,
            r.prior_states,
            r.newly_prepared,
            r.jobs,
            r.published_states,
            r.published_jobs,
            r.volumes,
            r.new_volumes,
            r.copied_index_bytes,
            r.attempted_work,
            r.commits,
            r.max_job_states,
            r.max_volume_bytes,
            r.peak_index_scratch_bytes,
            r.artifact_bound,
            r.journal_bytes,
            r.reclaimed_journal_bytes,
            r.elapsed.as_secs_f64()
        );
    } else {
        println!(
            "Preparation: {} rows retained; {} rows in {} sealed volumes; {}.",
            r.prepared_states, r.published_states, r.volumes, r.stopped
        );
    }
    if r.complete {
        Ok(())
    } else {
        Err(format!("preparation stopped: {}; checkpoint retained", r.stopped).into())
    }
}
fn show_retirement(r: &RetireReport, json: bool, backend: &str) -> Result<()> {
    if json {
        println!(
            "{{\"backend\":\"{}\",\"solve_epoch\":\"{}\",\"layer\":{},\"states\":\"{}\",\"eligible\":true,\"complete\":{},\"dry_run\":{},\"marker_saved\":{},\"checkpoint_retained\":{},\"removed_files\":{},\"removed_bytes\":{},\"remaining_files\":{},\"remaining_bytes\":{},\"stop\":\"{}\",\"elapsed_seconds\":{}}}",
            backend,
            r.solve_epoch,
            r.layer,
            r.states,
            r.complete,
            r.dry_run,
            r.marker_saved,
            r.marker_saved,
            r.removed_files,
            r.removed_bytes,
            r.remaining_files,
            r.remaining_bytes,
            r.stopped,
            r.elapsed.as_secs_f64()
        );
    } else {
        println!(
            "Retirement: {} files / {} logical bytes removed; {} files / {} bytes remain; {}{}.",
            r.removed_files,
            r.removed_bytes,
            r.remaining_files,
            r.remaining_bytes,
            r.stopped,
            if r.dry_run { " (dry run)" } else { "" }
        );
    }
    if r.complete || r.dry_run {
        Ok(())
    } else {
        Err(format!("retirement stopped: {}; checkpoint retained", r.stopped).into())
    }
}
pub fn run(args: &[String]) -> Result<()> {
    let o = parse(args)?;
    if o.command == "solve-position-bundle" {
        let r = solve_bundle(
            o.input,
            o.shards.as_deref(),
            o.output.unwrap(),
            BundleSolveOptions {
                work: o.solve.work,
                reader: o.solve.reader,
                result_data_bytes: o.result_data_bytes,
                reuse_snapshot: o.solve.reuse_snapshot,
            },
        )?;
        if o.json {
            println!(
                "{{\"backend\":\"position-bundle-results-v1\",\"solve_epoch\":\"{}\",\"layer\":{},\"complete\":{},\"checkpoint_retained\":true,\"stop\":\"{}\",\"jobs\":\"{}\",\"completed_jobs\":\"{}\",\"states\":\"{}\",\"committed_states\":\"{}\",\"prior_states\":\"{}\",\"computed\":\"{}\",\"attempted_work\":\"{}\",\"transitions\":\"{}\",\"commits\":\"{}\",\"result_data_bound\":{},\"file_bytes\":{},\"elapsed_seconds\":{}}}",
                r.solve_epoch,
                r.layer,
                r.complete,
                r.stopped,
                r.jobs,
                r.completed_jobs,
                r.states,
                r.committed_states,
                r.prior_states,
                r.computed,
                r.attempted_work,
                r.transitions,
                r.commits,
                r.result_data_bound,
                r.file_bytes,
                r.elapsed.as_secs_f64()
            );
        } else {
            println!(
                "Packed worker: {} of {} rows durable; {} new; {}.",
                r.committed_states, r.states, r.computed, r.stopped
            );
        }
        return if r.complete {
            Ok(())
        } else {
            Err(format!("packed worker stopped: {}; checkpoint retained", r.stopped).into())
        };
    }
    if o.command == "solve-position-job" {
        let r = solve_job(o.input, o.shards.as_deref(), o.output.unwrap(), o.solve)?;
        if o.json {
            println!(
                "{{\"backend\":\"position-job-result-v{}\",\"solve_epoch\":\"{}\",\"saved\":true,\"layer\":{},\"states\":\"{}\",\"transitions\":\"{}\",\"file_bytes\":{},\"elapsed_seconds\":{}}}",
                if r.solve_epoch == 0 { 1 } else { 2 },
                r.solve_epoch,
                r.layer,
                r.states,
                r.transitions,
                r.file_bytes,
                r.elapsed.as_secs_f64()
            );
        } else {
            println!(
                "Solved {} layer-{} graphs; {} cuts; {:.3} seconds.",
                r.states,
                r.layer,
                r.transitions,
                r.elapsed.as_secs_f64()
            );
        }
        return Ok(());
    }
    if [
        "prepare-mutable-stream",
        "ingest-mutable-bundle",
        "ingest-mutable-job",
        "retire-mutable-job",
        "retire-mutable-bundle",
    ]
    .contains(&o.command.as_str())
    {
        let source = ShardedPositionStore::open(
            &o.input,
            MutableOpenLimits {
                cache_bytes: o.solve.reader.cache_bytes,
                canonical_branches: o.solve.reader.canonical_branches,
                ..o.native_open
            },
        )?;
        if ["retire-mutable-job", "retire-mutable-bundle"].contains(&o.command.as_str()) {
            let r = if o.command == "retire-mutable-bundle" {
                source.retire_bundle(o.job.unwrap(), o.result.unwrap(), o.retire)?
            } else {
                source.retire_job(o.job.unwrap(), o.result.unwrap(), o.retire)?
            };
            return show_retirement(&r, o.json, "mutable-job-retirement-v1");
        }
        if o.command == "prepare-mutable-stream" {
            let r = source.prepare_stream(o.output.as_ref().unwrap(), preparation_options(&o))?;
            return show_preparation(&r, o.json);
        }
        if o.command == "ingest-mutable-bundle" {
            let r = source.ingest_bundle(o.job.unwrap(), o.result.unwrap(), o.native_limits)?;
            if o.json {
                println!(
                    "{{\"backend\":\"mutable-bundle-ingest-v1\",\"solve_epoch\":\"{}\",\"complete\":{},\"checkpoint_retained\":true,\"stop\":\"{}\",\"jobs\":\"{}\",\"completed_jobs\":\"{}\",\"prior_jobs\":\"{}\",\"applied\":\"{}\",\"work\":\"{}\",\"transitions\":\"{}\",\"applied_shards\":\"{}\",\"pending\":{},\"source_phase\":\"{}\",\"source_solved\":\"{}\",\"source_verified\":{},\"elapsed_seconds\":{}}}",
                    r.status.source.solve_epoch,
                    r.complete,
                    r.stopped,
                    r.jobs,
                    r.completed_jobs,
                    r.prior_jobs,
                    r.applied,
                    r.work,
                    r.transitions,
                    r.applied_shards,
                    r.status.pending,
                    r.status.source.phase,
                    r.status.source.solved,
                    r.status.source.phase == Phase::Complete,
                    r.elapsed.as_secs_f64()
                );
            } else {
                println!(
                    "Native packed ingestion: {} of {} tasks; {} rows committed; {}.",
                    r.completed_jobs, r.jobs, r.applied, r.stopped
                );
            }
            return if r.complete {
                Ok(())
            } else {
                Err(format!(
                    "native ingestion stopped: {}; checkpoint retained",
                    r.stopped
                )
                .into())
            };
        }
        let r = source.ingest_job(o.job.unwrap(), o.result.unwrap(), o.native_limits)?;
        if o.json {
            println!(
                "{{\"backend\":\"mutable-job-ingest-v1\",\"solve_epoch\":\"{}\",\"job_complete\":{},\"complete\":{},\"checkpoint_retained\":true,\"stop\":\"{}\",\"position\":\"{}\",\"total\":\"{}\",\"applied\":\"{}\",\"work\":\"{}\",\"applied_shards\":\"{}\",\"committed_source_rows\":\"{}\",\"pending\":{}}}",
                r.status.source.solve_epoch,
                r.complete(),
                r.complete(),
                r.stopped,
                r.position,
                r.total,
                r.applied,
                r.work,
                r.applied_shards,
                r.committed_source_rows,
                r.status.pending
            );
        } else {
            println!(
                "Native job ingestion: {} of {} rows; {}.",
                r.position, r.total, r.stopped
            );
        }
        return if r.complete() {
            Ok(())
        } else {
            Err(format!(
                "native ingestion stopped: {}; checkpoint retained",
                r.stopped
            )
            .into())
        };
    }
    let mut source = PositionStore::open(
        &o.input,
        OpenLimits {
            cache_bytes: o.solve.reader.cache_bytes,
            canonical_branches: o.solve.reader.canonical_branches,
        },
    )?;
    if ["retire-position-job", "retire-position-bundle"].contains(&o.command.as_str()) {
        let r = if o.command == "retire-position-bundle" {
            source.retire_bundle(o.job.unwrap(), o.result.unwrap(), o.retire)?
        } else {
            source.retire_job(o.job.unwrap(), o.result.unwrap(), o.retire)?
        };
        return show_retirement(&r, o.json, "position-job-retirement-v1");
    }
    if o.command == "restart-position-solving" {
        let s = source.restart_solving(o.from_verified)?;
        if o.json {
            println!(
                "{{\"backend\":\"position-store-v2\",\"phase\":\"{}\",\"solve_epoch\":\"{}\",\"recomputing\":{},\"states\":\"{}\",\"expanded\":\"{}\",\"solved\":\"{}\",\"verified\":\"{}\",\"reused_verified_prefix\":\"{}\",\"root_future_margin\":null}}",
                s.phase,
                s.solve_epoch,
                s.recomputing,
                s.states,
                s.expanded,
                s.solved,
                s.verified,
                s.reused_verified_prefix
            );
        } else {
            println!(
                "Solve epoch {}; {} verified rows retained; census {} unchanged. Phase: {}.",
                s.solve_epoch, s.reused_verified_prefix, s.states, s.phase
            );
        }
        return Ok(());
    }
    if o.command == "prepare-position-jobs" {
        let r = source.export_jobs(o.output.unwrap(), o.export)?;
        if o.json {
            println!(
                "{{\"backend\":\"position-jobs-v{}\",\"solve_epoch\":\"{}\",\"saved\":true,\"layer\":{},\"states\":\"{}\",\"jobs\":\"{}\",\"max_job_states\":\"{}\",\"file_bytes\":{},\"input_max_remaining\":{},\"elapsed_seconds\":{}}}",
                if r.solve_epoch == 0 { 1 } else { 2 },
                r.solve_epoch,
                r.layer,
                r.states,
                r.jobs,
                r.max_job_states,
                r.file_bytes,
                if r.layer == 0 {
                    "null".into()
                } else {
                    (r.layer - 1).to_string()
                },
                r.elapsed.as_secs_f64()
            );
        } else {
            println!(
                "Prepared {} layer-{} graphs in {} ordered jobs; {} logical bytes.",
                r.states, r.layer, r.jobs, r.file_bytes
            );
        }
        return Ok(());
    }
    if o.command == "prepare-position-stream" {
        let r = source.prepare_stream(o.output.as_ref().unwrap(), preparation_options(&o))?;
        return show_preparation(&r, o.json);
    }
    if o.command == "prepare-position-bundles" {
        let r = source.export_job_bundles(
            o.output.unwrap(),
            BundleExportOptions {
                jobs: o.export,
                volume_bytes: o.bundle_bytes,
                index_scratch_bytes: o.index_scratch_bytes,
            },
        )?;
        let j = &r.jobs;
        if o.json {
            println!(
                "{{\"backend\":\"position-job-bundles-v1\",\"solve_epoch\":\"{}\",\"saved\":true,\"layer\":{},\"states\":\"{}\",\"jobs\":\"{}\",\"volumes\":\"{}\",\"max_job_states\":\"{}\",\"file_bytes\":{},\"max_volume_bytes\":{},\"peak_index_scratch_bytes\":{},\"elapsed_seconds\":{}}}",
                j.solve_epoch,
                j.layer,
                j.states,
                j.jobs,
                r.volumes,
                j.max_job_states,
                j.file_bytes,
                r.max_volume_bytes,
                r.peak_index_scratch_bytes,
                j.elapsed.as_secs_f64()
            );
        } else {
            println!(
                "Prepared {} rows in {} tasks / {} volumes.",
                j.states, j.jobs, r.volumes
            );
        }
        return Ok(());
    }
    if o.command == "ingest-position-bundle" {
        let r = source.ingest_bundle(o.job.unwrap(), o.result.unwrap(), o.export.work)?;
        if o.json {
            println!(
                "{{\"backend\":\"position-bundle-ingest-v1\",\"solve_epoch\":\"{}\",\"complete\":{},\"checkpoint_retained\":true,\"stop\":\"{}\",\"jobs\":\"{}\",\"completed_jobs\":\"{}\",\"prior_jobs\":\"{}\",\"applied\":\"{}\",\"work\":\"{}\",\"transitions\":\"{}\",\"commits\":\"{}\",\"source_phase\":\"{}\",\"source_solved\":\"{}\",\"source_verified\":{},\"elapsed_seconds\":{}}}",
                r.status.solve_epoch,
                r.complete,
                r.stopped,
                r.jobs,
                r.completed_jobs,
                r.prior_jobs,
                r.applied,
                r.work,
                r.transitions,
                r.commits,
                r.status.phase,
                r.status.solved,
                r.status.phase == Phase::Complete,
                r.elapsed.as_secs_f64()
            );
        } else {
            println!(
                "Packed ingestion: {} of {} tasks complete; {} rows applied; {}.",
                r.completed_jobs, r.jobs, r.applied, r.stopped
            );
        }
        return if r.complete {
            Ok(())
        } else {
            Err(format!(
                "packed ingestion stopped: {}; checkpoint retained",
                r.stopped
            )
            .into())
        };
    }
    let r = source.ingest_job(o.job.unwrap(), o.result.unwrap(), o.export.work)?;
    if o.json {
        println!(
            "{{\"backend\":\"position-job-ingest-v{}\",\"solve_epoch\":\"{}\",\"job_complete\":{},\"stop\":\"{}\",\"total\":\"{}\",\"prior_applied\":\"{}\",\"applied\":\"{}\",\"position\":\"{}\",\"work\":\"{}\",\"transitions\":\"{}\",\"commits\":\"{}\",\"source_phase\":\"{}\",\"source_verified\":{},\"source_solved\":\"{}\",\"elapsed_seconds\":{}}}",
            if r.status.solve_epoch == 0 { 1 } else { 2 },
            r.status.solve_epoch,
            r.complete(),
            r.stopped,
            r.total,
            r.prior_applied,
            r.applied,
            r.position,
            r.work,
            r.transitions,
            r.commits,
            r.status.phase,
            r.status.phase == Phase::Complete,
            r.status.solved,
            r.elapsed.as_secs_f64()
        );
    } else {
        println!(
            "Job {}/{} rows ingested; {} new rows committed. Source phase: {}.",
            r.position, r.total, r.applied, r.status.phase
        );
    }
    if !r.complete() {
        return Err(format!("job ingestion stopped: {}; checkpoint retained", r.stopped).into());
    }
    Ok(())
}
