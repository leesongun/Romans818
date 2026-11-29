use crate::Result;
use shark_engine::{BoardSize, Game, topology::Graph};
use shark_store::{
    MutableOpenLimits, OpenLimits, PositionStore, ShardedPositionStore,
    pack::sharded::{ShardExportOptions, ShardOpenLimits, ShardedPack},
};
use std::{fs, path::PathBuf, time::Duration};
const HELP: &str = "Physical graph-pack shards and a globally closed catalog

  shark tablebase shard-position-store DATABASE --output CATALOG [budgets]
  shark tablebase extend-position-shards DATABASE --output CATALOG [budgets]
  shark tablebase shard-mutable-store DIRECTORY --output CATALOG [budgets]
  shark tablebase extend-mutable-shards DIRECTORY --output CATALOG [budgets]
  shark tablebase verify-shards CATALOG [budgets]
  shark tablebase status-shards CATALOG [--json]
  shark tablebase probe-shards CATALOG [--size N --drawn HEX | --load GAME]

  --shard-bits N       Hash-prefix bits per edge layer, 0..16 (default 4)
  --max-part-states N  Per-part record cap (default 1000000)
  --max-artifact-mb N  New catalog plus completed part files (default 1024 MiB)
  --sort-mb N          Record buffer, 1..1024 MiB (default 4)
  --scratch-mb N       Transient sort/part/index staging limit (default 256 MiB)
  --merge-fan-in N     Open sort inputs, 2..64 (default 16)
  --block-entries N    Records per part block, 1..4096 (default 512)
  --max-remaining N    Publish a closed solved prefix after census
  --cache-mb N         Source or shared reader cache, 1..1024 MiB (default 16)
  --open-parts N       Reader handle limit, 1..64 (default 8)
  --open-shards N      Mutable source handle cap, 1..64 (default 4)
  --shard-mb N         Mutable source data-file cap (default 1024)
  --control-mb N       Mutable source control-file cap (default 1024)
  --canonical-branches N  Allowed labeling budget (default 256)
  --max-states N       Selected/new record cap (default 1000000)
  --max-work N         Graph operations (default 10000)
  --max-transitions N  Attempted cuts (default 500000)
  --time-ms N          Cooperative work cap (default 2000)
  --no-time-limit      Remove the time cap; other caps remain
  --json              Machine-readable output

One edge/hash partition is sorted at a time. Parts use R818GP03 and require their
R818GC01/R818GC02 catalog; they do not individually claim dependency closure. Publication
replaces only the catalog after all selected data has been checked and synced.
Pre-publication failures remove the new generation and preserve the prior one.
Old generations are retained for existing readers. Scratch excludes the source,
retained generations, filesystem metadata and completed output, which has its
own artifact budget. Export is not resumable. No full 5x5 job starts implicitly.

extend-position-shards reuses a matching immutable prefix and validates new layers
against the combined catalog. State/part/artifact caps cover new data; work also
covers a separate union verification pass. Repeating a covered bound writes
nothing. Layout changes and decreasing bounds require an explicit replacement.
One publisher owns a catalog. Current catalogs may reference multiple generations;
keep every referenced generation, including those shared by older snapshots.
Mutable source commands use an aggregate database cache, at least 1 MiB per
open shard plus control, and quiesce source writes through publication. Their
output must be outside the source directory. Input/output partition widths
can differ; no intermediate single-file index is created.
";
struct Options {
    command: String,
    input: PathBuf,
    output: Option<PathBuf>,
    export: ShardExportOptions,
    open: ShardOpenLimits,
    size: Option<BoardSize>,
    drawn: Option<u64>,
    load: Option<PathBuf>,
    json: bool,
    mutable: MutableOpenLimits,
}
fn mib(value: &str) -> Result<u64> {
    Ok(value
        .parse::<u64>()?
        .checked_mul(1 << 20)
        .filter(|n| *n != 0)
        .ok_or("MiB limit must be positive and fit in u64 bytes")?)
}
fn parse(args: &[String]) -> Result<Options> {
    if args.iter().any(|v| ["--help", "-h"].contains(&v.as_str())) {
        println!("{HELP}");
        std::process::exit(0);
    }
    let command = args.first().ok_or("missing shard command")?.clone();
    let mutable = ["shard-mutable-store", "extend-mutable-shards"].contains(&command.as_str());
    let exporting =
        mutable || ["shard-position-store", "extend-position-shards"].contains(&command.as_str());
    let working = exporting || command == "verify-shards";
    let query = command == "probe-shards";
    let mut o = Options {
        command,
        input: PathBuf::new(),
        output: None,
        export: ShardExportOptions::default(),
        open: ShardOpenLimits::default(),
        size: None,
        drawn: None,
        load: None,
        json: false,
        mutable: MutableOpenLimits::default(),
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
            "--output" if exporting => o.output = Some(value()?.into()),
            "--shard-bits" if exporting => o.export.partition_bits = value()?.parse()?,
            "--max-part-states" if exporting => o.export.max_part_states = value()?.parse()?,
            "--max-artifact-mb" if exporting => o.export.artifact_bytes = mib(value()?)?,
            "--scratch-mb" if exporting => o.export.sort.scratch_bytes = mib(value()?)?,
            "--sort-mb" if exporting => {
                let n: usize = value()?.parse()?;
                if !(1..=1024).contains(&n) {
                    return Err("sort buffer must be 1..1024 MiB".into());
                }
                o.export.sort.buffer_bytes = n * (1 << 20);
            }
            "--merge-fan-in" if exporting => o.export.sort.merge_fan_in = value()?.parse()?,
            "--block-entries" if exporting => o.export.pack.block_entries = value()?.parse()?,
            "--max-remaining" if exporting => o.export.pack.max_remaining = Some(value()?.parse()?),
            "--cache-mb" => {
                let n: usize = value()?.parse()?;
                if !(1..=1024).contains(&n) {
                    return Err("cache must be 1..1024 MiB".into());
                }
                o.open.cache_bytes = n * (1 << 20);
            }
            "--open-parts" if !exporting => {
                o.open.open_parts = value()?.parse()?;
                if !(1..=64).contains(&o.open.open_parts) {
                    return Err("open parts must be 1..64".into());
                }
            }
            "--canonical-branches" => o.open.canonical_branches = value()?.parse()?,
            "--open-shards" if mutable => o.mutable.open_shards = value()?.parse()?,
            "--shard-mb" if mutable => o.mutable.shard_file_bytes = mib(value()?)?,
            "--control-mb" if mutable => o.mutable.control_file_bytes = mib(value()?)?,
            "--max-states" if working => o.export.pack.work.states = value()?.parse()?,
            "--max-work" if working => o.export.pack.work.work = value()?.parse()?,
            "--max-transitions" if working => o.export.pack.work.transitions = value()?.parse()?,
            "--time-ms" if working => {
                o.export.pack.work.time = Some(Duration::from_millis(value()?.parse()?))
            }
            "--no-time-limit" if working => o.export.pack.work.time = None,
            "--size" if query => o.size = Some(BoardSize::new(value()?.parse()?)?),
            "--load" if query => o.load = Some(value()?.into()),
            "--drawn" if query => {
                let v = value()?;
                o.drawn = Some(u64::from_str_radix(v.strip_prefix("0x").unwrap_or(v), 16)?);
            }
            _ if !arg.starts_with('-') && o.input.as_os_str().is_empty() => o.input = arg.into(),
            _ => return Err(format!("unexpected shard argument {arg:?}; use --help").into()),
        }
    }
    if o.input.as_os_str().is_empty() || (exporting && o.output.is_none()) {
        return Err("shard command needs an input; export also requires --output".into());
    }
    if o.load.is_some() && o.drawn.is_some() {
        return Err("choose --load or --drawn".into());
    }
    Ok(o)
}
pub fn run(args: &[String]) -> Result<()> {
    let o = parse(args)?;
    if [
        "shard-position-store",
        "extend-position-shards",
        "shard-mutable-store",
        "extend-mutable-shards",
    ]
    .contains(&o.command.as_str())
    {
        let path = o.output.expect("parsed output");
        let r = if ["shard-mutable-store", "extend-mutable-shards"].contains(&o.command.as_str()) {
            let s = ShardedPositionStore::open(
                &o.input,
                MutableOpenLimits {
                    cache_bytes: o.open.cache_bytes,
                    canonical_branches: o.open.canonical_branches,
                    ..o.mutable
                },
            )?;
            if o.command == "extend-mutable-shards" {
                s.extend_shards(path, o.export)?
            } else {
                s.export_shards(path, o.export)?
            }
        } else {
            let s = PositionStore::open(
                &o.input,
                OpenLimits {
                    cache_bytes: o.open.cache_bytes,
                    canonical_branches: o.open.canonical_branches,
                },
            )?;
            if o.command == "extend-position-shards" {
                s.extend_shards(path, o.export)?
            } else {
                s.export_shards(path, o.export)?
            }
        };
        if o.json {
            println!(
                "{{\"backend\":\"graph-shards-v{}\",\"saved\":true,\"states\":\"{}\",\"parts\":\"{}\",\"blocks\":\"{}\",\"file_bytes\":{},\"largest_part_states\":\"{}\",\"largest_part_bytes\":{},\"source_root_covered\":{},\"transitions\":\"{}\",\"elapsed_seconds\":{},\"peak_scratch_bytes\":{},\"scratch_bytes_written\":{},\"sort_initial_runs\":\"{}\",\"sort_merge_passes\":{},\"sort_max_open_runs\":{},\"sort_peak_live_runs\":{},\"sort_buffer_bytes\":{},\"new_states\":\"{}\",\"reused_states\":\"{}\",\"new_parts\":\"{}\",\"reused_parts\":\"{}\",\"new_file_bytes\":{},\"reused_file_bytes\":{}}}",
                r.catalog_version,
                r.states,
                r.parts,
                r.blocks,
                r.file_bytes,
                r.max_part_states,
                r.max_part_bytes,
                r.source_root_covered,
                r.transitions,
                r.elapsed.as_secs_f64(),
                r.peak_scratch_bytes,
                r.scratch_bytes_written,
                r.sort_initial_runs,
                r.sort_merge_passes,
                r.sort_max_open_runs,
                r.sort_peak_live_runs,
                r.sort_buffer_bytes,
                r.new_states,
                r.reused_states,
                r.new_parts,
                r.reused_parts,
                r.new_file_bytes,
                r.reused_file_bytes
            );
        } else {
            println!(
                "Published {} values in {} physical parts; {} logical artifact bytes; {:.3} seconds.",
                r.states,
                r.parts,
                r.file_bytes,
                r.elapsed.as_secs_f64()
            );
            println!(
                "Largest part {} states; peak transient staging {} bytes. Prior generations are retained.",
                r.max_part_states, r.peak_scratch_bytes
            );
            println!(
                "{} new values, {} reused; {} newly written logical bytes.",
                r.new_states, r.reused_states, r.new_file_bytes
            );
        }
        return Ok(());
    }
    let p = ShardedPack::open(&o.input, o.open)?;
    if o.command == "probe-shards" {
        let g = if let Some(path) = o.load {
            let game = Game::from_record(&fs::read_to_string(path)?)?;
            if o.size.is_some_and(|s| s != game.position().size()) {
                return Err("--size disagrees with loaded game".into());
            }
            Graph::from_position(game.position())
        } else if o.size.is_some() || o.drawn.is_some() {
            Graph::from_drawn(o.size.unwrap_or_default(), o.drawn.unwrap_or(0))?
        } else {
            p.root_graph()
        };
        let v = p.probe(g)?;
        if o.json {
            println!(
                "{{\"backend\":\"graph-shards-v{}\",\"covered\":{},\"exact\":{},\"future_margin\":{},\"action_code\":{},\"prefix_captures\":{}}}",
                p.info()?.catalog_version,
                v.is_some(),
                v.is_some(),
                v.map(|v| v.value.to_string())
                    .unwrap_or_else(|| "null".into()),
                v.and_then(|v| v.best)
                    .map(|a| a.code().to_string())
                    .unwrap_or_else(|| "null".into()),
                v.map(|v| v.prefix_captures).unwrap_or(0)
            );
        } else if let Some(v) = v {
            println!(
                "Exact future margin {:+}; input-graph action {:?}",
                v.value, v.best
            );
        } else {
            println!("Graph not covered by this catalog");
        }
        return Ok(());
    }
    let report = if o.command == "verify-shards" {
        Some(p.verify(o.export.pack.work)?)
    } else {
        None
    };
    let info = p.info()?;
    let stats = p.cache_stats()?;
    if o.json {
        let verification = report
            .map(|r| {
                format!(
                    ",\"bellman_verified\":true,\"transitions\":\"{}\",\"elapsed_seconds\":{}",
                    r.transitions,
                    r.elapsed.as_secs_f64()
                )
            })
            .unwrap_or_default();
        println!(
            "{{\"backend\":\"graph-shards-v{}\",\"states\":\"{}\",\"parts\":\"{}\",\"file_bytes\":{},\"catalog_bytes\":{},\"partition_bits\":{},\"hash_bits\":{},\"max_edges\":{},\"root_future_margin\":{},\"source_root_covered\":{},\"cache_bytes\":{},\"cached_payload_bytes\":{},\"open_parts\":{},\"part_open_limit\":{},\"part_opens\":\"{}\",\"part_evictions\":\"{}\",\"cached_parts\":{},\"part_cache_hits\":\"{}\",\"part_cache_evictions\":\"{}\",\"catalog_page_reads\":\"{}\",\"block_reads\":\"{}\"{verification}}}",
            info.catalog_version,
            info.states,
            info.parts,
            info.file_bytes,
            info.catalog_bytes,
            info.partition_bits,
            info.hash_bits,
            info.max_edges,
            info.root_future_margin
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            info.source_root_covered,
            info.cache_bytes,
            stats.cached_payload_bytes,
            stats.open_parts,
            info.open_parts,
            stats.part_opens,
            stats.part_evictions,
            stats.cached_parts,
            stats.part_cache_hits,
            stats.part_cache_evictions,
            stats.catalog_page_reads,
            stats.blocks.block_reads
        );
    } else {
        println!(
            "{} values, {} parts, {} logical bytes; source root margin {}; full verification this invocation={}",
            info.states,
            info.parts,
            info.file_bytes,
            info.root_future_margin
                .map(|v| format!("{v:+}"))
                .unwrap_or_else(|| "unknown".into()),
            report.is_some()
        );
    }
    Ok(())
}
