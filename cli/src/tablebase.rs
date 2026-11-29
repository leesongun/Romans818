use super::Result;
use shark_engine::{
    BoardSize,
    tablebase::{
        BuildLimits, BuildRequest, BuildStop, Builder, DEFAULT_CHUNK_ENTRIES, Database, Plan,
        Reader,
    },
};
use std::{
    env, fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

mod graphs;
mod jobs;
mod mutable;
mod pack;
mod shards;
mod store;

const HELP: &str = "Persistent exact analysis tools (work commands have bounded defaults)

  shark tablebase plan [--size 5] [--max-remaining 60] [--json]
  shark tablebase build DIR --size N --max-remaining K [budgets]
  shark tablebase verify DIR --max-remaining K [--values] [budgets]
  shark tablebase probe DIR --drawn HEX [--json]
  shark tablebase bench [--size 5] [--max-remaining 3] [--json]
  shark tablebase census [--size 2] [--output FILE] [budgets]
  shark tablebase verify-graph FILE [budgets]
  shark tablebase build-store FILE [--size N] [budgets]
  shark tablebase verify-store FILE [budgets]
  shark tablebase status-store FILE [--json]
  shark tablebase probe-store FILE [--size N --drawn HEX] [--json]
  shark tablebase build-position-store FILE [--size N] [budgets]
  shark tablebase verify-position-store FILE [budgets]
  shark tablebase status-position-store FILE [--json]
  shark tablebase build-mutable-shards DIRECTORY [--size N] [budgets]
  shark tablebase status-mutable-shards DIRECTORY [--json]
  shark tablebase verify-mutable-shards DIRECTORY [budgets]
  shark tablebase probe-mutable-shards DIRECTORY [--size N --drawn HEX] [--json]
  shark tablebase restart-mutable-solving DIRECTORY [--from-verified] [--json]
  shark tablebase probe-position-store FILE [--size N --drawn HEX] [--json]
  shark tablebase pack-store FILE --output PACK [budgets]
  shark tablebase pack-position-store FILE --output PACK [sort/work budgets]
  shark tablebase prepare-mutable-stream DIRECTORY --output INPUTS [budgets]
  shark tablebase ingest-mutable-bundle DIRECTORY --job VOLUME --result RESULTS [budgets]
  shark tablebase retire-mutable-job DIRECTORY --job JOB --result RESULT [--dry-run]
  shark tablebase retire-mutable-bundle DIRECTORY --job VOLUME --result RESULTS [--dry-run]
  shark tablebase pack-mutable-shards DIRECTORY --output PACK [sort/work budgets]
  shark tablebase shard-mutable-store DIRECTORY --output CATALOG [budgets]
  shark tablebase extend-mutable-shards DIRECTORY --output CATALOG [budgets]
  shark tablebase shard-position-store FILE --output CATALOG [budgets]
  shark tablebase extend-position-shards FILE --output CATALOG [budgets]
  shark tablebase prepare-position-jobs FILE --output DIRECTORY [budgets]
  shark tablebase solve-position-job JOB --output RESULT [--graph-shards CATALOG] [budgets]
  shark tablebase ingest-position-job FILE --job JOB --result RESULT [budgets]
  shark tablebase restart-position-solving FILE [--from-verified] [--json]
  shark tablebase prepare-position-bundles FILE --output DIRECTORY [budgets]
  shark tablebase prepare-position-stream FILE --output DIRECTORY [budgets]
  shark tablebase solve-position-bundle FILE --output RESULTS [--graph-shards CATALOG]
  shark tablebase ingest-position-bundle FILE --job VOLUME --result RESULTS [budgets]
  shark tablebase retire-position-job FILE --job JOB --result RESULT [--dry-run]
  shark tablebase retire-position-bundle FILE --job VOLUME --result RESULTS [--dry-run]
  shark tablebase verify-shards CATALOG [budgets]
  shark tablebase status-shards CATALOG [--json]
  shark tablebase probe-shards CATALOG [--size N --drawn HEX] [--json]
  shark tablebase verify-pack PACK [budgets]
  shark tablebase status-pack PACK [--json]
  shark tablebase probe-pack PACK [--size N --drawn HEX] [--json]

Use census --help or build-store --help for graph tools and their separate budgets.

Options:
  --chunk-entries N   Power of two from 16 to 16777216 (default 1048576)
  --cache-mb N        Bounded predecessor cache, 1–1024 MiB (default 64)
  --max-states N      Maximum states evaluated per invocation (default 1048576)
  --max-chunks N      Maximum chunks built/verified (default 64)
  --time-ms N         Cooperative build time budget (default 60000)
  --no-time-limit    Remove the time cap; state/chunk budgets still apply
  --layer K          Build one layer; preceding layer must be complete
  --workers N        Task partition count; processes are started externally
  --worker I         Worker index, 0 <= I < N (default 0)
  --start-chunk N    Resume ordinal in an explicitly selected layer
  --edge-rate N      Assumed transition updates/sec per worker for plan
  --values          Verify Bellman values in addition to checksums
  --json            Machine-readable output; wide plan counts are strings

The raw-colex backend stores one byte per edge state, without Shark's
strategic reductions. Plan first. Bench is hard-limited to one million states
and removes its temporary database. No full 5×5 job is started implicitly.
";

struct Options {
    command: String,
    directory: Option<PathBuf>,
    size: Option<BoardSize>,
    remaining: Option<u8>,
    chunk_entries: u64,
    chunk_explicit: bool,
    cache_bytes: usize,
    limits: BuildLimits,
    layer: Option<u8>,
    workers: u32,
    worker: u32,
    start_chunk: u64,
    rate: Option<f64>,
    values: bool,
    json: bool,
    drawn: Option<u64>,
}

fn options(args: &[String]) -> Result<Options> {
    let mut args = args.iter();
    let command = args.next().map(String::as_str).unwrap_or("help");
    if ["help", "--help", "-h"].contains(&command) {
        println!("{HELP}");
        std::process::exit(0);
    }
    if !["plan", "build", "verify", "probe", "bench"].contains(&command) {
        return Err(format!("unknown tablebase command {command:?}").into());
    }
    let mut result = Options {
        command: command.into(),
        directory: None,
        size: None,
        remaining: None,
        chunk_entries: DEFAULT_CHUNK_ENTRIES,
        chunk_explicit: false,
        cache_bytes: 64 * 1024 * 1024,
        limits: BuildLimits::default(),
        layer: None,
        workers: 1,
        worker: 0,
        start_chunk: 0,
        rate: None,
        values: false,
        json: false,
        drawn: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .map(String::as_str)
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "--size" => result.size = Some(BoardSize::new(value()?.parse()?)?),
            "--max-remaining" => result.remaining = Some(value()?.parse()?),
            "--chunk-entries" => {
                result.chunk_entries = value()?.parse()?;
                result.chunk_explicit = true;
            }
            "--cache-mb" => {
                let mb: usize = value()?.parse()?;
                if !(1..=1024).contains(&mb) {
                    return Err("cache budget must be between 1 and 1024 MiB".into());
                }
                result.cache_bytes = mb * 1024 * 1024;
            }
            "--max-states" => result.limits.states = value()?.parse()?,
            "--max-chunks" => result.limits.chunks = value()?.parse()?,
            "--time-ms" => result.limits.time = Some(Duration::from_millis(value()?.parse()?)),
            "--no-time-limit" => result.limits.time = None,
            "--layer" => result.layer = Some(value()?.parse()?),
            "--workers" => result.workers = value()?.parse()?,
            "--worker" => result.worker = value()?.parse()?,
            "--start-chunk" => result.start_chunk = value()?.parse()?,
            "--edge-rate" => {
                let rate: f64 = value()?.parse()?;
                if !rate.is_finite() || rate <= 0.0 {
                    return Err("edge rate must be a finite positive number".into());
                }
                result.rate = Some(rate);
            }
            "--drawn" => {
                let text = value()?;
                result.drawn = Some(u64::from_str_radix(
                    text.strip_prefix("0x").unwrap_or(text),
                    16,
                )?);
            }
            "--values" => result.values = true,
            "--json" => result.json = true,
            _ if arg.starts_with('-') => {
                return Err(format!("unknown tablebase option {arg:?}").into());
            }
            _ if result.directory.is_none() => result.directory = Some(arg.into()),
            _ => return Err("only one tablebase directory may be specified".into()),
        }
    }
    if result.workers == 0 || result.worker >= result.workers {
        return Err("worker index must be less than a nonzero worker count".into());
    }
    if result.command == "plan" && result.directory.is_some() {
        return Err("plan accepts no directory and creates no database".into());
    }
    if result.layer.is_some() && result.command != "build" {
        return Err("--layer is only valid for build".into());
    }
    if result.values && result.command != "verify" {
        return Err("--values is only valid for verify".into());
    }
    if result.drawn.is_some() && result.command != "probe" {
        return Err("--drawn is only valid for probe".into());
    }
    if result.command == "build"
        && result.layer.is_none()
        && (result.workers != 1 || result.start_chunk != 0)
    {
        return Err("worker partitions and --start-chunk require --layer".into());
    }
    if ["bench", "verify", "probe"].contains(&result.command.as_str())
        && (result.workers != 1 || result.worker != 0 || result.start_chunk != 0)
    {
        return Err("worker partitions apply to build, and worker counts to plan".into());
    }
    Ok(result)
}

fn human_bytes(bytes: u128) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", units[unit])
}

fn print_plan(plan: &Plan, options: &Options) -> Result<()> {
    let seconds = options
        .rate
        .map(|rate| plan.transitions as f64 / rate / f64::from(options.workers));
    if seconds.is_some_and(|value| !value.is_finite()) {
        return Err("assumed edge rate produces a non-finite time estimate".into());
    }
    if options.json {
        let layers = plan.layers.iter().map(|l| format!("{{\"remaining\":{},\"states\":\"{}\",\"chunks\":\"{}\",\"transitions\":\"{}\",\"bytes\":\"{}\"}}", l.remaining,l.states,l.chunks,l.transitions,l.bytes)).collect::<Vec<_>>().join(",");
        println!(
            "{{\"schema_version\":1,\"backend\":\"raw-colex-v1\",\"size\":{},\"states\":\"{}\",\"transitions\":\"{}\",\"bytes\":\"{}\",\"chunks\":\"{}\",\"peak_layer_pair_payload_bytes\":\"{}\",\"chunk_entries\":{},\"workers\":{},\"assumed_updates_per_second\":{},\"optimistic_compute_seconds\":{},\"layers\":[{layers}]}}",
            plan.size.side(),
            plan.states,
            plan.transitions,
            plan.bytes,
            plan.chunks,
            plan.peak_layer_pair_bytes,
            plan.chunk_entries,
            options.workers,
            options
                .rate
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            seconds
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into())
        );
    } else {
        println!("Backend: raw-colex-v1; every edge mask, without strategic compression");
        println!(
            "Board: {}×{} boxes; remaining layers 0..={}",
            plan.size.side(),
            plan.size.side(),
            plan.layers.last().unwrap().remaining
        );
        println!(
            "States: {}; transition updates: {}",
            plan.states, plan.transitions
        );
        println!(
            "Persistent storage including chunk headers: {} ({} bytes)",
            human_bytes(plan.bytes),
            plan.bytes
        );
        println!(
            "Peak adjacent-layer payloads: {}",
            human_bytes(plan.peak_layer_pair_bytes)
        );
        println!(
            "Files: {}; payload entries/chunk: {}",
            plan.chunks, plan.chunk_entries
        );
        if let Some(seconds) = seconds {
            println!(
                "Optimistic compute-only extrapolation: {:.2} days ({:.2} years) at {} updates/sec × {} workers",
                seconds / 86400.0,
                seconds / (86400.0 * 365.25),
                options.rate.unwrap(),
                options.workers
            );
        }
        println!(
            "Large-scale I/O, scheduling, backups, and verification are additional. This command creates no database."
        );
    }
    Ok(())
}

fn print_build(report: &shark_engine::tablebase::BuildReport, json: bool) {
    if json {
        println!(
            "{{\"assigned_work_complete\":{},\"stop\":\"{}\",\"evaluated_states\":{},\"committed_states\":{},\"transitions\":\"{}\",\"built_chunks\":{},\"skipped_chunks\":{},\"elapsed_seconds\":{},\"next_layer\":{},\"next_chunk\":{},\"predecessor_chunk_reads\":{},\"predecessor_bytes_read\":{}}}",
            report.stopped == BuildStop::Complete,
            report.stopped,
            report.evaluated_states,
            report.committed_states,
            report.transitions,
            report.built_chunks,
            report.skipped_chunks,
            report.elapsed.as_secs_f64(),
            report
                .next_layer
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            report
                .next_chunk
                .map(|v| format!("\"{v}\""))
                .unwrap_or_else(|| "null".into()),
            report.reader.chunk_reads,
            report.reader.bytes_read
        );
    } else {
        println!(
            "Assigned work: {}; {} states committed in {} chunks; {} verified chunks skipped",
            report.stopped, report.committed_states, report.built_chunks, report.skipped_chunks
        );
        println!(
            "{} transitions in {:.3} seconds; {} predecessor bytes read (resume verification excluded)",
            report.transitions,
            report.elapsed.as_secs_f64(),
            report.reader.bytes_read
        );
        if let (Some(layer), Some(chunk)) = (report.next_layer, report.next_chunk) {
            println!("Resume task: --layer {layer} --start-chunk {chunk}");
        }
    }
}

struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "r818-calibration-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run(args: &[String]) -> Result<()> {
    if args.first().is_some_and(|c| {
        [
            "build-mutable-shards",
            "status-mutable-shards",
            "verify-mutable-shards",
            "probe-mutable-shards",
            "restart-mutable-solving",
        ]
        .contains(&c.as_str())
    }) {
        return mutable::run(args);
    }
    if args.first().is_some_and(|c| {
        [
            "prepare-position-jobs",
            "solve-position-job",
            "ingest-position-job",
            "restart-position-solving",
            "prepare-position-bundles",
            "prepare-position-stream",
            "prepare-mutable-stream",
            "ingest-mutable-bundle",
            "ingest-mutable-job",
            "retire-mutable-job",
            "retire-mutable-bundle",
            "solve-position-bundle",
            "ingest-position-bundle",
            "retire-position-job",
            "retire-position-bundle",
        ]
        .contains(&c.as_str())
    }) {
        return jobs::run(args);
    }
    if args.first().is_some_and(|c| {
        [
            "shard-position-store",
            "extend-position-shards",
            "shard-mutable-store",
            "extend-mutable-shards",
            "verify-shards",
            "status-shards",
            "probe-shards",
        ]
        .contains(&c.as_str())
    }) {
        return shards::run(args);
    }
    if args.first().is_some_and(|command| {
        [
            "pack-store",
            "pack-position-store",
            "pack-mutable-shards",
            "verify-pack",
            "status-pack",
            "probe-pack",
        ]
        .contains(&command.as_str())
    }) {
        return pack::run(args);
    }
    if args.first().is_some_and(|command| {
        [
            "build-store",
            "verify-store",
            "status-store",
            "probe-store",
            "build-position-store",
            "verify-position-store",
            "status-position-store",
            "probe-position-store",
        ]
        .contains(&command.as_str())
    }) {
        return store::run(args);
    }
    if args
        .first()
        .is_some_and(|command| ["census", "verify-graph"].contains(&command.as_str()))
    {
        return graphs::run(args);
    }
    let options = options(args)?;
    match options.command.as_str() {
        "plan" => {
            let size = options.size.unwrap_or_default();
            print_plan(
                &Plan::new(
                    size,
                    options.remaining.unwrap_or(size.edge_count()),
                    options.chunk_entries,
                )?,
                &options,
            )?;
        }
        "bench" => {
            if options.directory.is_some() {
                return Err("bench creates and removes its own temporary directory".into());
            }
            let size = options.size.unwrap_or_default();
            let remaining = options.remaining.unwrap_or(3.min(size.edge_count()));
            let plan = Plan::new(size, remaining, options.chunk_entries)?;
            if remaining == 0 || plan.states > 1_000_000 {
                return Err("calibration must contain 1–1000000 states and at least one remaining edge layer".into());
            }
            let temporary = Temporary::new()?;
            let database = Database::create(&temporary.0, size, options.chunk_entries)?;
            let report = Builder::new(database, options.cache_bytes)?
                .build(BuildRequest::sequential(remaining), options.limits.clone())?;
            if report.stopped != BuildStop::Complete {
                print_build(&report, options.json);
                return Err("calibration did not finish within its work budgets".into());
            }
            let rate =
                report.transitions as f64 / report.elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
            fs::remove_dir_all(&temporary.0)?;
            if options.json {
                println!(
                    "{{\"backend\":\"raw-colex-v1\",\"size\":{},\"max_remaining\":{},\"states\":{},\"transitions\":\"{}\",\"elapsed_seconds\":{},\"updates_per_second\":{},\"cache_bytes\":{},\"temporary_database_removed\":true}}",
                    size.side(),
                    remaining,
                    report.committed_states,
                    report.transitions,
                    report.elapsed.as_secs_f64(),
                    rate,
                    options.cache_bytes
                );
            } else {
                print_build(&report, false);
                println!(
                    "Calibration: {rate:.0} updates/sec, one process; predecessor cache fits this small job. Large-layer I/O is not measured."
                );
            }
        }
        "build" => {
            let path = options
                .directory
                .as_ref()
                .ok_or("build requires a database directory")?;
            let remaining = options
                .remaining
                .or(options.layer)
                .ok_or("build requires --max-remaining or --layer")?;
            let request = BuildRequest {
                max_remaining: remaining,
                layer: options.layer,
                worker: options.worker,
                workers: options.workers,
                start_chunk: options.start_chunk,
            };
            let database = if path.join("tablebase.r818").try_exists()? {
                let database = Database::open(path)?;
                if options.size.is_some_and(|size| size != database.size())
                    || (options.chunk_explicit && options.chunk_entries != database.chunk_entries())
                {
                    return Err(
                        "requested board/chunk configuration disagrees with existing tablebase"
                            .into(),
                    );
                }
                database
            } else {
                let size = options.size.unwrap_or_default();
                Plan::new(size, remaining, options.chunk_entries)?;
                Database::create(path, size, options.chunk_entries)?
            };
            let report = Builder::new(database, options.cache_bytes)?
                .build(request, options.limits.clone())?;
            print_build(&report, options.json);
        }
        "verify" | "probe" => {
            let path = options
                .directory
                .as_ref()
                .ok_or("verify/probe requires a database directory")?;
            let database = Database::open(path)?;
            if options.size.is_some_and(|size| size != database.size()) {
                return Err("--size disagrees with database".into());
            }
            if options.command == "probe" {
                let drawn = options.drawn.ok_or("probe requires --drawn HEX")?;
                let probe = Reader::new(database, options.cache_bytes)?.probe(drawn)?;
                if options.json {
                    match probe {
                        Some(p) => println!(
                            "{{\"found\":true,\"future_margin\":{},\"best_move\":{}}}",
                            p.value,
                            p.best_move
                                .map(|mv| format!("\"{mv}\""))
                                .unwrap_or_else(|| "null".into())
                        ),
                        None => println!("{{\"found\":false}}"),
                    }
                } else {
                    match probe {
                        Some(p) => println!(
                            "Exact future margin: {:+}; best move: {}",
                            p.value,
                            p.best_move
                                .map(|mv| mv.to_string())
                                .unwrap_or_else(|| "game over".into())
                        ),
                        None => println!("Position is not covered by the available chunks."),
                    }
                }
            } else {
                let remaining = options.remaining.ok_or("verify requires --max-remaining")?;
                let complete = if options.values {
                    let result = Reader::new(database, options.cache_bytes)?.verify_values(
                        remaining,
                        options.limits.states,
                        options.limits.chunks,
                    )?;
                    let complete = !result.truncated && result.missing_chunks == 0;
                    if options.json {
                        println!(
                            "{{\"bellman_verified\":{complete},\"checked_states\":{},\"checked_chunks\":{},\"missing_chunks\":{},\"truncated\":{}}}",
                            result.checked_states,
                            result.checked_chunks,
                            result.missing_chunks,
                            result.truncated
                        );
                    } else {
                        println!(
                            "Bellman verification: {} states, {} missing chunks, truncated={}",
                            result.checked_states, result.missing_chunks, result.truncated
                        );
                    }
                    complete
                } else {
                    let result = database.inspect(remaining, options.limits.chunks)?;
                    let complete = !result.truncated && result.missing_chunks == 0;
                    if options.json {
                        println!(
                            "{{\"checksums_complete\":{complete},\"present_states\":{},\"checked_chunks\":{},\"missing_chunks\":{},\"truncated\":{}}}",
                            result.present_states,
                            result.checked_chunks,
                            result.missing_chunks,
                            result.truncated
                        );
                    } else {
                        println!(
                            "Checksum verification: {} states, {} missing chunks, truncated={}",
                            result.present_states, result.missing_chunks, result.truncated
                        );
                    }
                    complete
                };
                if !complete {
                    return Err(
                        "verification incomplete: missing data or a work limit was reached".into(),
                    );
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}
