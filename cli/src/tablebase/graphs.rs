use crate::Result;
use shark_engine::{
    BoardSize, Game,
    topology::{
        Graph,
        capture::Normalization,
        census::{CensusLimits, ReducedSpace, ReducedTable},
        packed::LoadLimits,
    },
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const HELP: &str = "Exact graph quotient tools

  shark tablebase census [--size 5] [--drawn HEX | --load GAME] [--output FILE]
  shark tablebase verify-graph FILE

  --max-states N        State cap (census 10000; verification 1000000)
  --max-transitions N   Per-phase move cap (census 500000; verification 10000000)
  --canonical-branches N  Labeling branches per graph (default 256)
  --time-ms N           Total cooperative time cap (census 2000; verification 30000)
  --no-time-limit       Remove time cap; state and move caps still apply
  --max-bytes N         Input file size cap for verify-graph (default 67108864)
  --json                Machine-readable report
  --capture-prefixes    Census with exact capture-prefix normalization (new format)

Census enumerates graph identities directly in memory. Complete means the
normalized DAG reachable from this root, not coverage of every raw position.
Only a complete census can be solved and saved. Tables contain exact values and optimal actions;
loading checks every graph, dependency, and Bellman value. Tables apply to any
board containing a covered graph. This is a bounded small-table tool, not an
external-memory full-board solver. A partial run never replaces an output file.
";

struct Options {
    verify: bool,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    load: Option<PathBuf>,
    size: Option<BoardSize>,
    drawn: Option<u64>,
    limits: CensusLimits,
    bytes: u64,
    json: bool,
    normalization: Normalization,
}

fn options(args: &[String]) -> Result<Options> {
    let verify = args[0] == "verify-graph";
    let defaults = LoadLimits::default();
    let mut result = Options {
        verify,
        input: None,
        output: None,
        load: None,
        size: None,
        drawn: None,
        limits: if verify {
            defaults.verification
        } else {
            CensusLimits::default()
        },
        bytes: defaults.bytes,
        json: false,
        normalization: Normalization::None,
    };
    let mut args = args.iter().skip(1);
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
            "--json" => result.json = true,
            "--capture-prefixes" if !verify => {
                result.normalization = Normalization::CapturePrefixes
            }
            "--max-states" => result.limits.states = value()?.parse()?,
            "--max-transitions" => result.limits.transitions = value()?.parse()?,
            "--canonical-branches" => result.limits.canonical_branches = value()?.parse()?,
            "--time-ms" => result.limits.time = Some(Duration::from_millis(value()?.parse()?)),
            "--no-time-limit" => result.limits.time = None,
            "--max-bytes" if verify => result.bytes = value()?.parse()?,
            "--size" if !verify => result.size = Some(BoardSize::new(value()?.parse()?)?),
            "--load" if !verify => result.load = Some(value()?.into()),
            "--output" if !verify => result.output = Some(value()?.into()),
            "--drawn" if !verify => {
                let text = value()?;
                result.drawn = Some(u64::from_str_radix(
                    text.strip_prefix("0x").unwrap_or(text),
                    16,
                )?);
            }
            _ if verify && !arg.starts_with('-') && result.input.is_none() => {
                result.input = Some(arg.into())
            }
            _ => return Err(format!("unexpected graph-table argument {arg:?}; use --help").into()),
        }
    }
    if result.load.is_some() && result.drawn.is_some() {
        return Err("choose either --load or --drawn".into());
    }
    if verify && result.input.is_none() {
        return Err("verify-graph requires a file".into());
    }
    Ok(result)
}

fn remaining_limits(options: &Options, started: Instant) -> CensusLimits {
    let mut limits = options.limits.clone();
    limits.time = limits
        .time
        .map(|limit| limit.saturating_sub(started.elapsed()));
    limits
}

pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    let started = Instant::now();
    if options.verify {
        let table = ReducedTable::load(
            options.input.as_ref().expect("validated input"),
            LoadLimits {
                bytes: options.bytes,
                verification: options.limits,
            },
        )?;
        let backend = table.normalization().backend();
        if options.json {
            println!(
                "{{\"backend\":\"{backend}\",\"bellman_verified\":true,\"states\":{},\"max_coins\":{},\"max_edges\":{},\"packed_bytes\":{},\"elapsed_seconds\":{}}}",
                table.len(),
                table.max_coins(),
                table.max_edges(),
                table.packed_bytes(),
                started.elapsed().as_secs_f64()
            );
        } else {
            println!(
                "Verified {} exact graph values and optimal actions; {} bytes; at most {} coins / {} edges.",
                table.len(),
                table.packed_bytes(),
                table.max_coins(),
                table.max_edges()
            );
        }
        return Ok(());
    }
    let graph = if let Some(path) = &options.load {
        let game = Game::from_record(&fs::read_to_string(path)?)?;
        if options
            .size
            .is_some_and(|size| size != game.position().size())
        {
            return Err("--size disagrees with the loaded game".into());
        }
        Graph::from_position(game.position())
    } else {
        Graph::from_drawn(options.size.unwrap_or_default(), options.drawn.unwrap_or(0))?
    };
    let space = ReducedSpace::enumerate_with(
        graph,
        options.normalization,
        remaining_limits(&options, started),
    );
    let table = if space.complete() {
        let table = space.solve_with_limits(remaining_limits(&options, started))?;
        table.verify(remaining_limits(&options, started))?;
        if let Some(path) = &options.output {
            table.save(path)?;
        }
        Some(table)
    } else {
        None
    };
    let value = table
        .as_ref()
        .and_then(|table| table.lookup(space.root().key))
        .map(|entry| entry.value + i16::from(space.root().captures));
    let backend = space.normalization().backend();
    let normalization_captures = space.prefix_captures();
    let root_prefix_captures = space.root().captures;
    if options.json {
        let layers = space
            .layer_counts()
            .iter()
            .map(|(edges, count)| format!("{{\"remaining\":{edges},\"states\":{count}}}"))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{{\"backend\":\"{backend}\",\"normalization_captures\":{normalization_captures},\"root_prefix_captures\":{root_prefix_captures},\"complete\":{},\"stop\":\"{}\",\"states\":{},\"attempted_transitions\":{},\"stored_transitions\":{},\"canonical_branches\":{},\"enumeration_seconds\":{},\"elapsed_seconds\":{},\"root_future_margin\":{},\"packed_bytes\":{},\"saved\":{},\"layers\":[{layers}]}}",
            space.complete(),
            space.stopped(),
            space.states().len(),
            space.attempted_transitions(),
            space.stored_transitions(),
            space.canonical_branches(),
            space.elapsed().as_secs_f64(),
            started.elapsed().as_secs_f64(),
            value
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into()),
            table
                .as_ref()
                .map(|t| t.packed_bytes().to_string())
                .unwrap_or_else(|| "null".into()),
            table.is_some() && options.output.is_some()
        );
    } else {
        println!(
            "{backend} census: {} states, {} attempted / {} distinct moves; {}.",
            space.states().len(),
            space.attempted_transitions(),
            space.stored_transitions(),
            space.stopped()
        );
        if let Some(table) = &table {
            println!(
                "Exact root future margin: {:+}; packed table: {} bytes; saved={}",
                value.expect("root exists in complete table"),
                table.packed_bytes(),
                options.output.is_some()
            );
        } else {
            println!("Partial census; these counts are not a full-board state estimate.");
        }
    }
    if options.output.is_some() && table.is_none() {
        return Err("incomplete graph census; no output file was written".into());
    }
    Ok(())
}
