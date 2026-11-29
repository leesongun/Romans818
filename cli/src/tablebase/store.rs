use crate::Result;
use shark_engine::{
    BoardSize, Game,
    topology::{Graph, capture::Normalization},
};
use shark_store::{OpenLimits, Phase, PositionStore, Report, Status, Stop, Store, WorkLimits};
use std::{fs, path::PathBuf, time::Duration};

const HELP: &str = "Transactional external-memory graph solving

  shark tablebase build-store FILE [--size N | --load GAME] [--drawn HEX]
  shark tablebase verify-store FILE
  shark tablebase status-store FILE
  shark tablebase probe-store FILE [--size N --drawn HEX | --load GAME]
  shark tablebase build-position-store FILE [--size N | --load GAME] [--drawn HEX]
  shark tablebase verify-position-store FILE
  shark tablebase status-position-store FILE
  shark tablebase probe-position-store FILE [--size N --drawn HEX | --load GAME]

  --capture-prefixes    Exact prefix normalization (default for a new store)
  --plain-graphs        Isomorphism only; independent storage/recurrence reference
  --canonical-branches N  Labeling cap (default 256; existing identity is retained)
  --cache-mb N          Database cache, 1..1024 MiB (default 16)
  --max-states N        Total distinct persisted graphs (default 1000000)
  --max-work N          Graph operations this invocation, across phases (default 10000)
  --max-transitions N   Actions attempted this invocation (default 500000)
  --batch-states N      Operations per durable transaction, 1..4096 (default 64)
  --time-ms N           Cooperative work time, excluding open/setup (default 2000)
  --no-time-limit       Remove time cap; state/work/action caps still apply
  --census-only         Stop before solving (build commands)
  --json                Machine-readable output; wide counts are decimal strings

The database performs a descending frontier census, ascending exact solve, then
canonical/closure/Bellman verification. Batches commit together with their restart
cursor. Rerun build-store FILE to resume with the same identity; source/policy
arguments are optional on resume and explicit mismatches are rejected. A partial
run returns failure with a retained checkpoint. Only complete verified stores
serve exact analysis through --graph-store FILE. Complete means the normalized
DAG reachable from this root, not lookup coverage of every raw position.
One process owns a store at a time. This is an external index, not a distributed
full-5x5 launch plan. No workers or full solve are started implicitly.

Position stores retain ranked physical board representatives and score bytes.
Hashes select buckets; full reconstructed graph identities resolve collisions.
They use --position-store FILE for analysis, with the same work/checkpoint rules.
Graph stores use pack-store export; position stores use pack-position-store
with bounded external sorting. Both deduplicate by exact graph isomorphism.
";

struct Options {
    command: String,
    path: PathBuf,
    size: Option<BoardSize>,
    drawn: Option<u64>,
    load: Option<PathBuf>,
    normalization: Option<Normalization>,
    open: OpenLimits,
    work: WorkLimits,
    json: bool,
    positions: bool,
    census_only: bool,
}
enum Backend {
    Graph(Store),
    Position(PositionStore),
}
macro_rules! dispatch {
    ($store:expr, $method:ident($($arg:expr),* $(,)?)) => {
        match $store { Backend::Graph(s) => s.$method($($arg),*), Backend::Position(s) => s.$method($($arg),*) }
    };
}
impl Backend {
    fn name(&self) -> &'static str {
        match self {
            Self::Graph(_) => "graph-store-v1",
            Self::Position(s) => {
                if s.format_version() == 2 {
                    "position-store-v2"
                } else {
                    "position-store-v1"
                }
            }
        }
    }
    fn open(options: &Options) -> Result<Self> {
        Ok(if options.positions {
            Self::Position(PositionStore::open(&options.path, options.open)?)
        } else {
            Self::Graph(Store::open(&options.path, options.open)?)
        })
    }
    fn create(options: &Options) -> Result<Self> {
        let policy = options
            .normalization
            .unwrap_or(Normalization::CapturePrefixes);
        Ok(if options.positions {
            let (size, drawn) = board(options)?;
            Self::Position(PositionStore::create(
                &options.path,
                size,
                drawn,
                policy,
                options.open,
            )?)
        } else {
            Self::Graph(Store::create(
                &options.path,
                graph(options)?,
                policy,
                options.open,
            )?)
        })
    }
}
fn options(args: &[String]) -> Result<Options> {
    if args.iter().any(|a| ["--help", "-h"].contains(&a.as_str())) {
        println!("{HELP}");
        std::process::exit(0);
    }
    let input_command = args.first().ok_or("missing graph-store command")?;
    let positions = input_command.ends_with("position-store");
    let command = input_command.replace("position-store", "store");
    let mut result = Options {
        command,
        path: PathBuf::new(),
        size: None,
        drawn: None,
        load: None,
        normalization: None,
        open: OpenLimits::default(),
        work: WorkLimits::default(),
        json: false,
        positions,
        census_only: false,
    };
    let building = result.command == "build-store";
    let working = building || result.command == "verify-store";
    let query = building || result.command == "probe-store";
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .map(String::as_str)
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--json" => result.json = true,
            "--cache-mb" => {
                let mb: usize = value()?.parse()?;
                if !(1..=1024).contains(&mb) {
                    return Err("cache must be 1..1024 MiB".into());
                }
                result.open.cache_bytes = mb * 1024 * 1024;
            }
            "--canonical-branches" => result.open.canonical_branches = value()?.parse()?,
            "--capture-prefixes" if building => {
                result.normalization = Some(Normalization::CapturePrefixes)
            }
            "--plain-graphs" if building => result.normalization = Some(Normalization::None),
            "--size" if query => result.size = Some(BoardSize::new(value()?.parse()?)?),
            "--load" if query => result.load = Some(value()?.into()),
            "--drawn" if query => {
                let text = value()?;
                result.drawn = Some(u64::from_str_radix(
                    text.strip_prefix("0x").unwrap_or(text),
                    16,
                )?);
            }
            "--max-states" if working => result.work.states = value()?.parse()?,
            "--max-work" if working => result.work.work = value()?.parse()?,
            "--max-transitions" if working => result.work.transitions = value()?.parse()?,
            "--batch-states" if working => result.work.batch_states = value()?.parse()?,
            "--time-ms" if working => {
                result.work.time = Some(Duration::from_millis(value()?.parse()?))
            }
            "--no-time-limit" if working => result.work.time = None,
            "--census-only" if building => result.census_only = true,
            _ if !arg.starts_with('-') && result.path.as_os_str().is_empty() => {
                result.path = arg.into()
            }
            _ => return Err(format!("unexpected graph-store argument {arg:?}; use --help").into()),
        }
    }
    if result.path.as_os_str().is_empty() {
        return Err("graph-store command requires a file".into());
    }
    if result.load.is_some() && result.drawn.is_some() {
        return Err("choose either --load or --drawn".into());
    }
    if !(1..=4096).contains(&result.work.batch_states) {
        return Err("batch size must be 1..4096".into());
    }
    Ok(result)
}
fn board(options: &Options) -> Result<(BoardSize, u64)> {
    if let Some(path) = &options.load {
        let game = Game::from_record(&fs::read_to_string(path)?)?;
        if options.size.is_some_and(|s| s != game.position().size()) {
            return Err("--size disagrees with loaded game".into());
        }
        Ok((game.position().size(), game.position().drawn()))
    } else {
        Ok((options.size.unwrap_or_default(), options.drawn.unwrap_or(0)))
    }
}
fn graph(options: &Options) -> Result<Graph> {
    let (size, drawn) = board(options)?;
    Ok(Graph::from_drawn(size, drawn)?)
}
fn print(status: &Status, report: Option<&Report>, json: bool, backend: &str) {
    let complete = status.phase == Phase::Complete;
    let root = status
        .root_future_margin
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".into());
    if json {
        let work=report.map(|r|format!(",\"stop\":\"{}\",\"attempted_work\":\"{}\",\"committed_work\":\"{}\",\"attempted_transitions\":\"{}\",\"commits\":\"{}\",\"elapsed_seconds\":{}",r.stopped,r.work,r.committed_work,r.transitions,r.commits,r.elapsed.as_secs_f64())).unwrap_or_default();
        println!(
            "{{\"backend\":\"{backend}\",\"normalization\":\"{}\",\"phase\":\"{}\",\"complete\":{complete},\"states\":\"{}\",\"expanded\":\"{}\",\"solved\":\"{}\",\"verified\":\"{}\",\"committed_transitions\":\"{}\",\"root_future_margin\":{root},\"cache_bytes\":{},\"file_bytes\":{},\"solved_prefix_edges\":{},\"solve_epoch\":\"{}\",\"recomputing\":{},\"reused_verified_prefix\":\"{}\"{work}}}",
            status.normalization.backend(),
            status.phase,
            status.states,
            status.expanded,
            status.solved,
            status.verified,
            status.transitions,
            status.cache_bytes,
            status.file_bytes,
            status
                .solved_prefix_edges
                .map(|e| e.to_string())
                .unwrap_or_else(|| "null".into()),
            status.solve_epoch,
            status.recomputing,
            status.reused_verified_prefix
        );
    } else {
        println!(
            "{backend}: {}; {} distinct graphs, {} expanded / {} solved / {} verified.",
            status.phase, status.states, status.expanded, status.solved, status.verified
        );
        if let Some(value) = status.root_future_margin {
            println!("Exact root future margin: {value:+}");
        }
        if let Some(edges) = status.solved_prefix_edges {
            println!("Solved values cover the enumerated prefix through {edges} edges.");
        }
        if let Some(r) = report {
            println!(
                "{}; {} graph operations committed in {} transactions; {:.3} seconds.",
                r.stopped,
                r.committed_work,
                r.commits,
                r.elapsed.as_secs_f64()
            );
        }
        println!(
            "{} bytes on disk; {}-byte configured cache.",
            status.file_bytes, status.cache_bytes
        );
    }
}
pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    let has_source = options.size.is_some() || options.drawn.is_some() || options.load.is_some();
    let store = if options.command == "build-store" {
        if options.path.metadata().is_ok_and(|m| m.len() != 0) {
            let mut store = Backend::open(&options)?;
            if has_source && !dispatch!(&store, matches_root(graph(&options)?)) {
                return Err("source graph disagrees with existing graph-store root".into());
            }
            if let Backend::Position(s) = &store {
                if has_source && board(&options)?.0 != s.board_size() {
                    return Err("board size disagrees with existing position store".into());
                }
            }
            if options
                .normalization
                .is_some_and(|n| n != dispatch!(&store, normalization()))
            {
                return Err("normalization disagrees with existing graph store".into());
            }
            if options.open.canonical_branches > dispatch!(&store, labeling_limit()) {
                dispatch!(
                    &mut store,
                    raise_labeling_limit(options.open.canonical_branches)
                )?;
            }
            store
        } else {
            Backend::create(&options)?
        }
    } else {
        Backend::open(&options)?
    };
    if options.command == "status-store" {
        print(
            &dispatch!(&store, status())?,
            None,
            options.json,
            store.name(),
        );
        return Ok(());
    }
    if options.command == "probe-store" {
        let input = if has_source {
            graph(&options)?
        } else {
            dispatch!(&store, root_graph())
        };
        let probe = dispatch!(&store, probe(input))?;
        if options.json {
            println!(
                "{{\"backend\":\"{}\",\"covered\":{},\"exact\":{},\"future_margin\":{},\"action_code\":{},\"prefix_captures\":{}}}",
                store.name(),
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
        } else if let Some(p) = probe {
            println!(
                "Exact future margin: {:+}; input-graph action {:?}",
                p.value, p.best
            );
        } else {
            println!("Graph not covered by this store");
        }
        return Ok(());
    }
    if options.command == "verify-store" {
        dispatch!(&store, restart_verification())?;
    }
    let report = if options.census_only {
        dispatch!(&store, census(options.work))?
    } else {
        dispatch!(&store, run(options.work))?
    };
    print(&report.status, Some(&report), options.json, store.name());
    if report.stopped != Stop::Complete
        && !(options.census_only && report.stopped == Stop::PhaseBoundary)
    {
        return Err(format!(
            "graph-store work stopped: {}; checkpoint retained",
            report.stopped
        )
        .into());
    }
    Ok(())
}
