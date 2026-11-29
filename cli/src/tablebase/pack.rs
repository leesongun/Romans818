use crate::Result;
use shark_engine::{BoardSize, Game, topology::Graph};
use shark_store::{
    MutableOpenLimits, OpenLimits, PositionStore, ShardedPositionStore, Store, WorkLimits,
    pack::{ExportOptions, Pack, PackOpenLimits, SortLimits},
    positions::PositionExportOptions,
};
use std::{fs, path::PathBuf, time::Duration};

const HELP: &str = "Compact immutable graph packs

  shark tablebase pack-store DATABASE --output PACK [budgets]
  shark tablebase pack-position-store DATABASE --output PACK [budgets]
  shark tablebase pack-mutable-shards DIRECTORY --output PACK [budgets]
  shark tablebase verify-pack PACK [budgets]
  shark tablebase status-pack PACK
  shark tablebase probe-pack PACK [--size N --drawn HEX | --load GAME]

  --output FILE       Destination for pack-store; replaced only after full validated export
  --block-entries N   Records per indexed block, 1..4096 (default 512)
  --max-remaining K   Export a closed solved lower prefix, even during database solving
  --cache-mb N        Disk cache, 1..1024 MiB (default 16)
  --canonical-branches N  Allowed normalization budget (default 256)
  --max-states N      Export/verification record cap (default 1000000)
  --max-work N        Export/verification graph operations (default 10000)
  --max-transitions N  Action cap (default 500000)
  --time-ms N         Cooperative work cap (default 2000)
  --no-time-limit     Remove time cap; state/work/action caps still apply
  --sort-mb N         Position export record buffer, 1..1024 MiB (default 4)
  --scratch-mb N      Position export logical staging limit in MiB (default 256)
  --merge-fan-in N    Position export open input runs, 2..64 (default 16)
  --open-shards N     Mutable source handle cap, 1..64 (default 4)
  --shard-mb N        Mutable source per-data-file cap (default 1024)
  --control-mb N      Mutable source control-file cap (default 1024)
  --json              Machine-readable output; wide counts are decimal strings

pack-store rechecks canonical keys, complete dependencies, exact scores and optimal
source actions while streaming. It checks each encoded block before publication.
Keys use exact prefix compression; one signed byte stores each score. Actions
are recovered from child values. The block index stays on disk. Read-only packs
can be shared by separate processes; no mutable database lock is required.
Opening checks the header, accessed index/blocks, and a covered recurrence. verify-pack
checks every record and dependency under the supplied budgets. No full 5x5 job
is started implicitly. Completed rooted packs need not cover every raw position.
pack-position-store reconstructs exact identities and externally sorts validated
rows into the same format. Its sort runs have context-bound checksums; memory,
scratch space and open input runs are bounded. Sorting/export is not resumable;
source solving remains resumable. Failure preserves the previous destination.
pack-mutable-shards streams directly from the sharded source, quiescing source
writes until publication finishes. It uses the aggregate cache budget and needs
at least 1 MiB for control plus every open shard. Output must be outside the
source directory. It supports the same verified full export or fresh lower prefix.
";

struct Options {
    command: String,
    input: PathBuf,
    output: Option<PathBuf>,
    cache: usize,
    branches: u64,
    block: u32,
    remaining: Option<u8>,
    work: WorkLimits,
    size: Option<BoardSize>,
    drawn: Option<u64>,
    load: Option<PathBuf>,
    json: bool,
    sort: SortLimits,
    mutable: MutableOpenLimits,
}
fn options(args: &[String]) -> Result<Options> {
    if args.iter().any(|a| ["--help", "-h"].contains(&a.as_str())) {
        println!("{HELP}");
        std::process::exit(0);
    }
    let command = args.first().ok_or("missing graph-pack command")?.clone();
    let mutable = command == "pack-mutable-shards";
    let sorting = command == "pack-position-store" || mutable;
    let packing = command == "pack-store" || sorting;
    let working = packing || command == "verify-pack";
    let probing = command == "probe-pack";
    let mut result = Options {
        command,
        input: PathBuf::new(),
        output: None,
        cache: 16 << 20,
        branches: 256,
        block: 512,
        remaining: None,
        work: WorkLimits::default(),
        size: None,
        drawn: None,
        load: None,
        json: false,
        sort: SortLimits::default(),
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
            "--json" => result.json = true,
            "--output" if packing => result.output = Some(value()?.into()),
            "--block-entries" if packing => result.block = value()?.parse()?,
            "--max-remaining" if packing => result.remaining = Some(value()?.parse()?),
            "--sort-mb" if sorting => {
                let mb: usize = value()?.parse()?;
                if !(1..=1024).contains(&mb) {
                    return Err("sort buffer must be 1..1024 MiB".into());
                }
                result.sort.buffer_bytes = mb * 1024 * 1024;
            }
            "--scratch-mb" if sorting => {
                result.sort.scratch_bytes = value()?
                    .parse::<u64>()?
                    .checked_mul(1 << 20)
                    .filter(|n| *n != 0)
                    .ok_or("scratch limit must be positive and fit in u64 bytes")?;
            }
            "--merge-fan-in" if sorting => {
                result.sort.merge_fan_in = value()?.parse()?;
                if !(2..=64).contains(&result.sort.merge_fan_in) {
                    return Err("merge fan-in must be 2..64".into());
                }
            }
            "--cache-mb" => {
                let mb: usize = value()?.parse()?;
                if !(1..=1024).contains(&mb) {
                    return Err("cache must be 1..1024 MiB".into());
                }
                result.cache = mb * 1024 * 1024;
            }
            "--canonical-branches" => result.branches = value()?.parse()?,
            "--open-shards" if mutable => result.mutable.open_shards = value()?.parse()?,
            "--shard-mb" | "--control-mb" if mutable => {
                let bytes = value()?
                    .parse::<u64>()?
                    .checked_mul(1 << 20)
                    .filter(|n| *n > 0)
                    .ok_or("invalid mutable file cap")?;
                if arg == "--shard-mb" {
                    result.mutable.shard_file_bytes = bytes;
                } else {
                    result.mutable.control_file_bytes = bytes;
                }
            }
            "--max-states" if working => result.work.states = value()?.parse()?,
            "--max-work" if working => result.work.work = value()?.parse()?,
            "--max-transitions" if working => result.work.transitions = value()?.parse()?,
            "--time-ms" if working => {
                result.work.time = Some(Duration::from_millis(value()?.parse()?))
            }
            "--no-time-limit" if working => result.work.time = None,
            "--size" if probing => result.size = Some(BoardSize::new(value()?.parse()?)?),
            "--load" if probing => result.load = Some(value()?.into()),
            "--drawn" if probing => {
                let text = value()?;
                result.drawn = Some(u64::from_str_radix(
                    text.strip_prefix("0x").unwrap_or(text),
                    16,
                )?);
            }
            _ if !arg.starts_with('-') && result.input.as_os_str().is_empty() => {
                result.input = arg.into()
            }
            _ => return Err(format!("unexpected graph-pack argument {arg:?}; use --help").into()),
        }
    }
    if result.input.as_os_str().is_empty() {
        return Err("graph-pack command requires a file".into());
    }
    if packing && result.output.is_none() {
        return Err("pack-store requires --output FILE".into());
    }
    if result.block == 0 || result.block > 4096 {
        return Err("block size must be 1..4096".into());
    }
    if result.remaining.is_some_and(|k| k > 100) {
        return Err("remaining-edge limit must be 0..100".into());
    }
    if result.load.is_some() && result.drawn.is_some() {
        return Err("choose --load or --drawn".into());
    }
    Ok(result)
}
pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    if ["pack-store", "pack-position-store", "pack-mutable-shards"]
        .contains(&options.command.as_str())
    {
        let open = OpenLimits {
            cache_bytes: options.cache,
            canonical_branches: options.branches,
        };
        let export = ExportOptions {
            block_entries: options.block,
            max_remaining: options.remaining,
            work: options.work,
        };
        let output = options.output.unwrap();
        let (report, sort) = if options.command == "pack-mutable-shards" {
            let source = ShardedPositionStore::open(
                &options.input,
                MutableOpenLimits {
                    cache_bytes: options.cache,
                    canonical_branches: options.branches,
                    ..options.mutable
                },
            )?;
            let report = source.export_pack(
                output,
                PositionExportOptions {
                    pack: export,
                    sort: options.sort,
                },
            )?;
            (
                report.pack,
                Some(("mutable-position-shards-v1".to_owned(), report.sort)),
            )
        } else if options.command == "pack-position-store" {
            let source = PositionStore::open(&options.input, open)?;
            let version = source.format_version();
            let report = source.export_pack(
                output,
                PositionExportOptions {
                    pack: export,
                    sort: options.sort,
                },
            )?;
            (
                report.pack,
                Some((format!("position-store-v{version}"), report.sort)),
            )
        } else {
            (
                Store::open(&options.input, open)?.export_pack(output, export)?,
                None,
            )
        };
        if options.json {
            let sorting = sort.as_ref().map(|(kind,s)|format!(",\"source_kind\":\"{kind}\",\"sort_initial_runs\":\"{}\",\"sort_merge_passes\":{},\"sort_max_open_runs\":{},\"sort_peak_live_runs\":{},\"sort_buffer_bytes\":{},\"peak_scratch_bytes\":{},\"scratch_bytes_written\":{}",s.initial_runs,s.merge_passes,s.max_open_runs,s.peak_live_runs,s.run_buffer_bytes,s.peak_scratch_bytes,s.scratch_bytes_written)).unwrap_or_default();
            println!(
                "{{\"backend\":\"graph-pack-v2\",\"saved\":true,\"states\":\"{}\",\"blocks\":\"{}\",\"file_bytes\":{},\"transitions\":\"{}\",\"elapsed_seconds\":{},\"max_coins\":{},\"max_edges\":{},\"source_root_covered\":{}{sorting}}}",
                report.states,
                report.blocks,
                report.file_bytes,
                report.transitions,
                report.elapsed.as_secs_f64(),
                report.max_coins,
                report.max_edges,
                report.source_root_covered
            );
        } else {
            println!(
                "Exported {} verified exact values in {} blocks; {} bytes; {:.3} seconds",
                report.states,
                report.blocks,
                report.file_bytes,
                report.elapsed.as_secs_f64()
            );
            if let Some((_, s)) = sort {
                println!(
                    "Sorted {} runs in {} merge passes; peak logical staging {} bytes.",
                    s.initial_runs, s.merge_passes, s.peak_scratch_bytes
                );
            }
        }
        return Ok(());
    }
    let pack = Pack::open(
        &options.input,
        PackOpenLimits {
            cache_bytes: options.cache,
            canonical_branches: options.branches,
        },
    )?;
    if options.command == "probe-pack" {
        let graph = if let Some(path) = options.load {
            let game = Game::from_record(&fs::read_to_string(path)?)?;
            if options.size.is_some_and(|s| s != game.position().size()) {
                return Err("--size disagrees with loaded game".into());
            }
            Graph::from_position(game.position())
        } else if options.size.is_some() || options.drawn.is_some() {
            Graph::from_drawn(options.size.unwrap_or_default(), options.drawn.unwrap_or(0))?
        } else {
            pack.root_graph()
        };
        let probe = pack.probe(graph)?;
        if options.json {
            println!(
                "{{\"backend\":\"graph-pack-v2\",\"covered\":{},\"exact\":{},\"future_margin\":{},\"action_code\":{},\"prefix_captures\":{}}}",
                probe.is_some(),
                probe.is_some(),
                probe
                    .map(|p| p.value.to_string())
                    .unwrap_or_else(|| "null".into()),
                probe
                    .and_then(|p| p.best)
                    .map(|a| a.code().to_string())
                    .unwrap_or_else(|| "null".into()),
                probe.map(|p| p.prefix_captures).unwrap_or(0)
            );
        } else if let Some(probe) = probe {
            println!(
                "Exact future margin: {:+}; input-graph action {:?}",
                probe.value, probe.best
            );
        } else {
            println!("Graph not covered by this pack");
        }
        return Ok(());
    }
    let report = if options.command == "verify-pack" {
        Some(pack.verify(options.work)?)
    } else {
        None
    };
    let info = pack.info()?;
    let stats = pack.cache_stats()?;
    if options.json {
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
            "{{\"backend\":\"graph-pack-v2\",\"normalization\":\"{}\",\"states\":\"{}\",\"blocks\":\"{}\",\"file_bytes\":{},\"root_future_margin\":{},\"cache_bytes\":{},\"cached_payload_bytes\":{},\"block_reads\":{},\"index_page_reads\":{},\"max_coins\":{},\"max_edges\":{},\"source_root_covered\":{}{verification}}}",
            info.normalization.backend(),
            info.states,
            info.blocks,
            info.file_bytes,
            info.root_future_margin
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            info.cache_bytes,
            stats.cached_payload_bytes,
            stats.block_reads,
            stats.index_page_reads,
            info.max_coins,
            info.max_edges,
            info.source_root_covered
        );
    } else {
        println!(
            "{} exact graph values, {} blocks, {} bytes; source root margin {}; full verification this invocation={}",
            info.states,
            info.blocks,
            info.file_bytes,
            info.root_future_margin
                .map(|v| format!("{v:+}"))
                .unwrap_or_else(|| "not covered".into()),
            report.is_some()
        );
    }
    Ok(())
}
