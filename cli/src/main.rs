use shark_engine::{
    Analysis, BoardSize, Game, Move, Player, RootOrdering, SearchLimits, Searcher, SharkPosition,
    topology::{
        census::{ExactGraphSource, ReducedTable},
        packed::LoadLimits,
    },
};
use std::{
    env,
    error::Error,
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
mod tablebase;

const HELP: &str = "The Shark — Romans818 native Dots and Boxes engine

Usage: shark <command> [options] [moves...]

Commands:
  board       Show a position after applying moves
  replay      Show every move; --json emits JSON lines
  analyze     Recommend a move with an exact value or a marked estimate
  play        Play in the terminal (human player 0 by default)
  tablebase   Plan, build, verify, and probe persistent exact analysis

Options:
  --size N          Boxes per side, 1–5 (default 5)
  --json            Machine-readable board, replay, or analysis output
  --load FILE       Load a native .r818 game record
  --save FILE       Save the resulting game, including undo/redo history
  --shark C:K:E     Import hexadecimal Shark core:corner:edge vectors
  --scores A,B      Completed-box scores for --shark (default 0,0)
  --turn N          Player to move for --shark, 0 or 1 (default 0)
  --time-ms N       Search time budget, default 1000; 0 returns immediately
  --nodes N         Search node budget, default 1000000; 0 searches no nodes
  --depth N         Maximum search depth in edges, 0–60 (default 60)
  --quiescence-plies N  Tactical horizon extension, 0–60 (default 0)
  --move-order MODE  natural|center (default natural)
  --root-order MODE  natural|rounded|fine root tie breaking (experimental; default natural)
  --corner-symmetry  Fold equivalent corner edges in search (default on)
  --no-corner-symmetry  Disable corner folding and duplicate-cut pruning
  --dual-bounds     Join proved lower/upper cache bounds (default on)
  --no-dual-bounds  Use single-report cache replacement
  --pvs             Use principal variation search (default on)
  --no-pvs          Use ordinary alpha-beta windows
  --material-bounds  Certify proved all-box wins early (default on)
  --no-material-bounds  Disable that search shortcut
  --tt-mb N         Transposition table budget, 0–1024 MiB (default 16)
  --tablebase DIR   Use a verified native tablebase for exact search leaves
  --reduced-table FILE  Use a verified packed graph table, across board sizes
  --graph-store FILE  Use a completed transactional graph store without loading all rows
  --position-store FILE  Use a completed compact physical-representative graph index
  --mutable-shards DIR  Use verified mutable graph shards for exact search
  --mutable-shard-mb N  Mutable data-file cap when opening (default 1024)
  --mutable-control-mb N  Mutable control-file cap when opening (default 1024)
  --graph-pack FILE   Use a compact immutable graph pack with a bounded disk cache
  --graph-shards FILE  Use an immutable graph catalog and physical parts
  --shard-open-parts N  Maximum open data parts, 1..64 (default 8)
  --tb-cache-mb N   Disk tablebase/store cache budget, 1–1024 MiB (default 64)
  --topology-edges N  Use graph identities with at most N edges left (default 0, opt-in)
  --topology-branches N  Graph labeling branch budget per node (default 256)
  --no-capture-prefixes  Disable optimal capture-prefix reductions (default on)
  --no-component-endings  Disable exact short-chain/path/loop search (default on)
  --unlimited       Remove time and node limits (depth limit still applies)
  --human 0|1|both   Human side for play; both disables automatic replies
  --help            Show this help
  --version         Show version

Moves accept Shark AB or Little Golem haa notation, case-insensitively.
Examples:
  shark replay --json AB BA CB BC
  shark analyze --size 2 --unlimited
  shark play --time-ms 500
";

struct Options {
    command: String,
    size: Option<BoardSize>,
    json: bool,
    load: Option<PathBuf>,
    save: Option<PathBuf>,
    shark: Option<SharkPosition>,
    scores: Option<[u8; 2]>,
    player: Option<Player>,
    moves: Vec<Move>,
    limits: SearchLimits,
    table_bytes: usize,
    human: Option<Player>,
    tablebase: Option<PathBuf>,
    reduced_table: Option<PathBuf>,
    graph_store: Option<PathBuf>,
    position_store: Option<PathBuf>,
    mutable_shards: Option<PathBuf>,
    mutable_shard_bytes: u64,
    mutable_control_bytes: u64,
    graph_pack: Option<PathBuf>,
    graph_shards: Option<PathBuf>,
    shard_open_parts: usize,
    tablebase_cache_bytes: usize,
    topology_remaining: u8,
    topology_branches: u64,
    capture_prefixes: bool,
    component_endings: bool,
    quiescence_plies: u8,
    center_ordering: bool,
    root_ordering: RootOrdering,
    corner_symmetry: bool,
    dual_bounds: bool,
    principal_variation_search: bool,
    material_bounds: bool,
}

fn options() -> Result<Options> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "--help".into());
    if ["--help", "-h", "help"].contains(&command.as_str()) {
        println!("{HELP}");
        std::process::exit(0);
    }
    if ["--version", "-V", "version"].contains(&command.as_str()) {
        println!("shark {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    if !["board", "replay", "analyze", "play"].contains(&command.as_str()) {
        return Err(format!("unknown command {command:?}; use --help").into());
    }
    let mut result = Options {
        command,
        size: None,
        json: false,
        load: None,
        save: None,
        shark: None,
        scores: None,
        player: None,
        moves: Vec::new(),
        limits: SearchLimits::default(),
        table_bytes: 16 * 1024 * 1024,
        human: Some(Player::Zero),
        tablebase: None,
        reduced_table: None,
        graph_store: None,
        position_store: None,
        mutable_shards: None,
        mutable_shard_bytes: 1 << 30,
        mutable_control_bytes: 1 << 30,
        graph_pack: None,
        graph_shards: None,
        shard_open_parts: 8,
        tablebase_cache_bytes: 64 * 1024 * 1024,
        topology_remaining: 0,
        topology_branches: 256,
        capture_prefixes: true,
        component_endings: true,
        quiescence_plies: 0,
        center_ordering: false,
        root_ordering: RootOrdering::Natural,
        corner_symmetry: true,
        dual_bounds: true,
        principal_variation_search: true,
        material_bounds: true,
    };
    let mut positional = false;
    while let Some(arg) = args.next() {
        if positional {
            result.moves.push(arg.parse()?);
            continue;
        }
        let value = |args: &mut std::iter::Skip<env::Args>| -> Result<String> {
            args.next()
                .ok_or_else(|| format!("missing value for {arg}").into())
        };
        match arg.as_str() {
            "--" => positional = true,
            "--help" | "-h" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "--size" => result.size = Some(BoardSize::new(value(&mut args)?.parse()?)?),
            "--json" => result.json = true,
            "--load" => result.load = Some(value(&mut args)?.into()),
            "--tablebase" => result.tablebase = Some(value(&mut args)?.into()),
            "--reduced-table" => result.reduced_table = Some(value(&mut args)?.into()),
            "--graph-store" => result.graph_store = Some(value(&mut args)?.into()),
            "--position-store" => result.position_store = Some(value(&mut args)?.into()),
            "--mutable-shards" => result.mutable_shards = Some(value(&mut args)?.into()),
            "--mutable-shard-mb" => {
                result.mutable_shard_bytes = value(&mut args)?
                    .parse::<u64>()?
                    .checked_mul(1 << 20)
                    .filter(|n| *n > 0)
                    .ok_or("invalid mutable shard cap")?
            }
            "--mutable-control-mb" => {
                result.mutable_control_bytes = value(&mut args)?
                    .parse::<u64>()?
                    .checked_mul(1 << 20)
                    .filter(|n| *n > 0)
                    .ok_or("invalid mutable control cap")?
            }
            "--graph-pack" => result.graph_pack = Some(value(&mut args)?.into()),
            "--graph-shards" => result.graph_shards = Some(value(&mut args)?.into()),
            "--shard-open-parts" => {
                result.shard_open_parts = value(&mut args)?.parse()?;
                if !(1..=64).contains(&result.shard_open_parts) {
                    return Err("shard open parts must be 1..64".into());
                }
            }
            "--topology-edges" => {
                result.topology_remaining = value(&mut args)?.parse()?;
                if result.topology_remaining > 60 {
                    return Err("topology threshold must be between 0 and 60".into());
                }
            }
            "--topology-branches" => result.topology_branches = value(&mut args)?.parse()?,
            "--capture-prefixes" => result.capture_prefixes = true,
            "--no-capture-prefixes" => result.capture_prefixes = false,
            "--no-component-endings" => result.component_endings = false,
            "--corner-symmetry" => result.corner_symmetry = true,
            "--no-corner-symmetry" => result.corner_symmetry = false,
            "--dual-bounds" => result.dual_bounds = true,
            "--no-dual-bounds" => result.dual_bounds = false,
            "--pvs" => result.principal_variation_search = true,
            "--no-pvs" => result.principal_variation_search = false,
            "--material-bounds" => result.material_bounds = true,
            "--no-material-bounds" => result.material_bounds = false,
            "--root-order" => {
                result.root_ordering = match value(&mut args)?.as_str() {
                    "natural" => RootOrdering::Natural,
                    "rounded" => RootOrdering::Rounded,
                    "fine" => RootOrdering::Fine,
                    _ => return Err("root ordering must be natural, rounded or fine".into()),
                };
            }
            "--move-order" => {
                result.center_ordering = match value(&mut args)?.as_str() {
                    "natural" => false,
                    "center" => true,
                    _ => return Err("move ordering must be natural or center".into()),
                };
            }
            "--quiescence-plies" => {
                result.quiescence_plies = value(&mut args)?.parse()?;
                if result.quiescence_plies > 60 {
                    return Err("quiescence limit must be between 0 and 60 plies".into());
                }
            }
            "--tb-cache-mb" => {
                let mb: usize = value(&mut args)?.parse()?;
                if !(1..=1024).contains(&mb) {
                    return Err("tablebase cache must be between 1 and 1024 MiB".into());
                }
                result.tablebase_cache_bytes = mb * 1024 * 1024;
            }
            "--save" => result.save = Some(value(&mut args)?.into()),
            "--shark" => result.shark = Some(value(&mut args)?.parse()?),
            "--scores" => {
                let text = value(&mut args)?;
                let (a, b) = text.split_once(',').ok_or("use --scores A,B")?;
                result.scores = Some([a.parse()?, b.parse()?]);
            }
            "--turn" => result.player = Some(Player::new(value(&mut args)?.parse()?)?),
            "--time-ms" => {
                result.limits.time = Some(Duration::from_millis(value(&mut args)?.parse()?))
            }
            "--nodes" => result.limits.nodes = Some(value(&mut args)?.parse()?),
            "--depth" => {
                result.limits.depth = value(&mut args)?.parse()?;
                if result.limits.depth > 60 {
                    return Err("depth must be between 0 and 60".into());
                }
            }
            "--tt-mb" => {
                let mb: usize = value(&mut args)?.parse()?;
                if mb > 1024 {
                    return Err("table budget must be between 0 and 1024 MiB".into());
                }
                result.table_bytes = mb * 1024 * 1024;
            }
            "--unlimited" => {
                result.limits.time = None;
                result.limits.nodes = None;
            }
            "--human" => {
                result.human = match value(&mut args)?.as_str() {
                    "0" => Some(Player::Zero),
                    "1" => Some(Player::One),
                    "both" => None,
                    _ => return Err("human side must be 0, 1, or both".into()),
                };
            }
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option {arg:?}; use --help").into());
            }
            _ => result.moves.push(arg.parse()?),
        }
    }
    if [
        result.graph_store.is_some(),
        result.position_store.is_some(),
        result.mutable_shards.is_some(),
        result.graph_pack.is_some(),
        result.graph_shards.is_some(),
        result.reduced_table.is_some(),
    ]
    .into_iter()
    .filter(|p| *p)
    .count()
        > 1
    {
        return Err(
            "choose one graph source: --graph-store, --position-store, --mutable-shards, --graph-pack, --graph-shards, or --reduced-table"
                .into(),
        );
    }
    if result.json && result.command == "play" {
        return Err("--json is available for board, replay, and analyze".into());
    }
    if result.load.is_some() && result.shark.is_some() {
        return Err("choose either --load or --shark as the initial position".into());
    }
    if result.shark.is_none() && (result.scores.is_some() || result.player.is_some()) {
        return Err("--scores and --turn apply to --shark positions".into());
    }
    Ok(result)
}

fn initial_game(options: &Options) -> Result<Game> {
    if let Some(path) = &options.load {
        let game = Game::from_record(&fs::read_to_string(path)?)?;
        if options
            .size
            .is_some_and(|size| size != game.position().size())
        {
            return Err("--size disagrees with the loaded game".into());
        }
        Ok(game)
    } else if let Some(shark) = options.shark {
        if options.size.is_some_and(|size| size != BoardSize::FIVE) {
            return Err("Shark vectors require --size 5".into());
        }
        Ok(Game::from_position(shark.to_position(
            options.scores.unwrap_or([0; 2]),
            options.player.unwrap_or(Player::Zero),
        )?))
    } else {
        Ok(Game::new(options.size.unwrap_or_default()))
    }
}

fn state_json(game: &Game, ply: usize, mv: Option<Move>, captures: u8) -> String {
    let p = game.position();
    let legacy = SharkPosition::from_position(p)
        .map(|s| {
            format!(
                ",\"core\":\"{:06x}\",\"corner\":\"{:04x}\",\"edge\":\"{:05x}\"",
                s.core(),
                s.corner(),
                s.edge()
            )
        })
        .unwrap_or_default();
    format!(
        "{{\"ply\":{ply},\"move\":{},\"captures\":{captures},\"size\":{},\"drawn\":\"{:015x}\",\"scores\":[{},{}],\"to_move\":{},\"turns\":{},\"completed_boxes\":{}{legacy}}}",
        mv.map(|m| format!("\"{m}\""))
            .unwrap_or_else(|| "null".into()),
        p.size().side(),
        p.drawn(),
        p.scores()[0],
        p.scores()[1],
        p.player() as u8,
        game.turns(),
        p.completed_boxes()
    )
}

fn make_searcher(
    size: BoardSize,
    options: &Options,
    reduced: Option<Arc<dyn ExactGraphSource>>,
) -> Result<Searcher> {
    let mut search = Searcher::new(size, options.table_bytes)?
        .with_topology_limit(options.topology_remaining)?
        .with_topology_branches(options.topology_branches)
        .with_capture_prefixes(options.capture_prefixes)
        .with_component_oracle(options.component_endings)
        .with_center_ordering(options.center_ordering)
        .with_root_ordering(options.root_ordering)
        .with_corner_symmetry(options.corner_symmetry)
        .with_dual_bounds(options.dual_bounds)
        .with_principal_variation_search(options.principal_variation_search)
        .with_material_bounds(options.material_bounds)
        .with_quiescence_limit(options.quiescence_plies)?;
    if let Some(path) = &options.tablebase {
        let database = shark_engine::tablebase::Database::open(path)?;
        let reader = shark_engine::tablebase::Reader::new(database, options.tablebase_cache_bytes)?;
        search = search.with_tablebase(reader)?;
    }
    if let Some(table) = reduced {
        search = search.with_graph_source(table);
    }
    Ok(search)
}

fn load_graph_source(options: &Options) -> Result<Option<Arc<dyn ExactGraphSource>>> {
    if let Some(path) = &options.mutable_shards {
        let available = options.tablebase_cache_bytes / (1 << 20);
        if available < 2 {
            return Err("mutable shards need at least 2 MiB aggregate cache".into());
        }
        let source = shark_store::ShardedPositionStore::open(
            path,
            shark_store::MutableOpenLimits {
                cache_bytes: options.tablebase_cache_bytes,
                open_shards: options.shard_open_parts.min(available - 1),
                canonical_branches: options.topology_branches,
                shard_file_bytes: options.mutable_shard_bytes,
                control_file_bytes: options.mutable_control_bytes,
            },
        )?;
        let s = source.status()?;
        if s.pending || s.source.phase != shark_store::Phase::Complete {
            return Err("mutable shards have not completed verification; resume tablebase build-mutable-shards".into());
        }
        Ok(Some(Arc::new(source)))
    } else if let Some(path) = &options.graph_shards {
        Ok(Some(Arc::new(
            shark_store::pack::sharded::ShardedPack::open(
                path,
                shark_store::pack::sharded::ShardOpenLimits {
                    cache_bytes: options.tablebase_cache_bytes,
                    canonical_branches: options.topology_branches,
                    open_parts: options.shard_open_parts,
                },
            )?,
        )))
    } else if let Some(path) = &options.position_store {
        let store = shark_store::PositionStore::open(
            path,
            shark_store::OpenLimits {
                cache_bytes: options.tablebase_cache_bytes,
                canonical_branches: options.topology_branches,
            },
        )?;
        if store.status()?.phase != shark_store::Phase::Complete {
            return Err("position store has not completed verification; resume tablebase build-position-store".into());
        }
        Ok(Some(Arc::new(store)))
    } else if let Some(path) = &options.graph_pack {
        Ok(Some(Arc::new(shark_store::pack::Pack::open(
            path,
            shark_store::pack::PackOpenLimits {
                cache_bytes: options.tablebase_cache_bytes,
                canonical_branches: options.topology_branches,
            },
        )?)))
    } else if let Some(path) = &options.graph_store {
        let store = shark_store::Store::open(
            path,
            shark_store::OpenLimits {
                cache_bytes: options.tablebase_cache_bytes,
                canonical_branches: options.topology_branches,
            },
        )?;
        if store.status()?.phase != shark_store::Phase::Complete {
            return Err(
                "graph store has not completed verification; resume tablebase build-store".into(),
            );
        }
        Ok(Some(Arc::new(store)))
    } else if let Some(path) = &options.reduced_table {
        let mut limits = LoadLimits::default();
        limits.verification.canonical_branches = options.topology_branches;
        Ok(Some(Arc::new(ReducedTable::load(path, limits)?)))
    } else {
        Ok(None)
    }
}

fn analyze(game: &Game, options: &Options) -> Result<Analysis> {
    Ok(
        make_searcher(game.position().size(), options, load_graph_source(options)?)?
            .analyze(game.position(), options.limits.clone())?,
    )
}

fn print_analysis(analysis: &Analysis, game: &Game, json: bool) {
    let mv = analysis.best_move.map(|m| m.to_string());
    if json {
        let pv = analysis
            .principal_variation
            .iter()
            .map(|m| format!("\"{m}\""))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{{\"search_method\":\"{}\",\"move_ordering\":\"{}\",\"evaluation\":\"{}\",\"heuristic_leaves\":{},\"root_ordering\":\"{}\",\"root_order_evaluations\":{},\"material_bounds\":{},\"material_cutoffs\":{},\"material_cache_hits\":{},\"quiescence_plies\":{},\"quiescence_nodes\":{},\"corner_symmetry\":{},\"corner_pruned\":{},\"dual_bounds\":{},\"bound_merges\":{},\"dual_hits\":{},\"principal_variation_search\":{},\"scout_searches\":{},\"scout_researches\":{},\"chain_hits\":{},\"component_nodes\":{},\"component_hits\":{},\"prefix_hits\":{},\"prefix_boxes\":{},\"playout_nodes\":{},\"simulations\":{},\"best_move\":{},\"future_margin\":{},\"projected_margin\":{},\"exact\":{},\"depth\":{},\"nodes\":{},\"elapsed_ms\":{},\"stop\":\"{}\",\"table_hits\":{},\"endgame_hits\":{},\"tablebase_hits\":{},\"reduced_hits\":{},\"topology_nodes\":{},\"topology_hits\":{},\"topology_branches\":{},\"topology_truncated\":{},\"table_bytes\":{},\"pv\":[{pv}]}}",
            analysis.search_method,
            if analysis.center_ordering {
                "center"
            } else {
                "natural"
            },
            analysis.evaluation,
            analysis.heuristic_leaves,
            analysis.root_ordering,
            analysis.root_order_evaluations,
            analysis.material_bounds,
            analysis.material_cutoffs,
            analysis.material_cache_hits,
            analysis.quiescence_limit,
            analysis.quiescence_nodes,
            analysis.corner_symmetry,
            analysis.corner_pruned,
            analysis.dual_bounds,
            analysis.bound_merges,
            analysis.dual_hits,
            analysis.principal_variation_search,
            analysis.scout_searches,
            analysis.scout_researches,
            analysis.chain_hits,
            analysis.component_nodes,
            analysis.component_hits,
            analysis.prefix_hits,
            analysis.prefix_boxes,
            analysis.playout_nodes,
            analysis.simulations,
            mv.map(|m| format!("\"{m}\""))
                .unwrap_or_else(|| "null".into()),
            analysis.value,
            analysis.projected_margin(game.position()),
            analysis.exact,
            analysis.completed_depth,
            analysis.nodes,
            analysis.elapsed.as_millis(),
            analysis.stopped,
            analysis.table_hits,
            analysis.endgame_hits,
            analysis.tablebase_hits,
            analysis.reduced_hits,
            analysis.topology_nodes,
            analysis.topology_hits,
            analysis.topology_branches,
            analysis.topology_truncated,
            analysis.table_bytes
        );
    } else {
        println!("Best move: {}", mv.unwrap_or_else(|| "game over".into()));
        println!(
            "Future margin for player {}: {:+} ({})",
            game.position().player() as u8,
            analysis.value,
            if analysis.exact { "exact" } else { "estimate" }
        );
        println!(
            "Projected final margin for player 0: {:+}",
            analysis.projected_margin(game.position())
        );
        println!(
            "Depth {}; {} nodes in {} ms; {}",
            analysis.completed_depth,
            analysis.nodes,
            analysis.elapsed.as_millis(),
            analysis.stopped
        );
        if analysis.root_ordering != RootOrdering::Natural {
            println!(
                "Root ordering: {}; {} model probes included in nodes",
                analysis.root_ordering, analysis.root_order_evaluations
            );
        }
        if analysis.material_cutoffs > 0 {
            println!(
                "All-box proofs: {}; {} from cached lower bounds",
                analysis.material_cutoffs, analysis.material_cache_hits
            );
        }
    }
}

/// Write a complete record before replacing the destination. Failed writes
/// leave an existing saved game intact.
fn save(game: &Game, path: &Path) -> Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or("save path must name a file")?
        .to_string_lossy();
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> io::Result<()> {
        file.write_all(game.to_record().as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(result?)
}

fn computer_turn(game: &mut Game, options: &Options, search: &mut Searcher) -> Result<()> {
    let player = game.position().player();
    while !game.position().is_over() && game.position().player() == player {
        let result = search.analyze(game.position(), options.limits.clone())?;
        print_analysis(&result, game, false);
        let mv = result.best_move.ok_or("search returned no move")?;
        let outcome = game.play(mv)?;
        println!(
            "Player {} plays {mv}, captures {}",
            player as u8,
            outcome.captures()
        );
    }
    Ok(())
}

fn play(game: &mut Game, options: &Options) -> Result<()> {
    let reduced = load_graph_source(options)?;
    let mut search = make_searcher(game.position().size(), options, reduced.clone())?;
    println!(
        "The Shark — enter a move, hint, go, undo, redo, history, save FILE, load FILE, new [SIZE], or quit."
    );
    println!("{}", game.position());
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut automatic_replies = true;
    loop {
        if automatic_replies
            && options.human.is_some_and(|human| {
                !game.position().is_over() && game.position().player() != human
            })
        {
            computer_turn(game, options, &mut search)?;
            println!("{}", game.position());
        }
        print!("shark> ");
        io::stdout().flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        let (command, rest) = line
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((line, ""));
        let result = (|| -> Result<bool> {
            match command.to_ascii_lowercase().as_str() {
                "quit" | "exit" => return Ok(false),
                "" => return Ok(true),
                "help" => println!(
                    "Enter AB or haa to draw an edge. hint analyzes; go plays a full turn. undo/redo change history. save FILE and load FILE use .r818 records. new [SIZE] resets the board. quit exits."
                ),
                "hint" | "analyze" => print_analysis(
                    &search.analyze(game.position(), options.limits.clone())?,
                    game,
                    false,
                ),
                "go" => {
                    computer_turn(game, options, &mut search)?;
                    automatic_replies = true;
                }
                "undo" => {
                    game.undo().ok_or("nothing to undo")?;
                    automatic_replies = false;
                }
                "redo" => {
                    game.redo().ok_or("nothing to redo")?;
                    automatic_replies = false;
                }
                "history" => println!(
                    "{}",
                    game.history()
                        .map(|m| m.to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
                "save" => {
                    if rest.is_empty() {
                        return Err("use save FILE".into());
                    }
                    save(game, Path::new(rest))?;
                    println!("Saved {rest}");
                }
                "load" => {
                    if rest.is_empty() {
                        return Err("use load FILE".into());
                    }
                    let loaded = Game::from_record(&fs::read_to_string(rest)?)?;
                    if loaded.position().size() != game.position().size() {
                        search = make_searcher(loaded.position().size(), options, reduced.clone())?;
                    }
                    *game = loaded;
                    automatic_replies = false;
                }
                "new" => {
                    let size = if rest.is_empty() {
                        game.position().size()
                    } else {
                        BoardSize::new(rest.parse()?)?
                    };
                    if size != game.position().size() {
                        search = make_searcher(size, options, reduced.clone())?;
                    }
                    *game = Game::new(size);
                    automatic_replies = true;
                }
                _ => {
                    game.play(line.parse()?)?;
                    automatic_replies = true;
                }
            }
            println!("{}", game.position());
            Ok(true)
        })();
        match result {
            Ok(false) => break,
            Ok(true) => {}
            Err(error) => eprintln!("shark: {error}"),
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("tablebase") {
        return tablebase::run(&env::args().skip(2).collect::<Vec<_>>());
    }
    let options = options()?;
    let mut game = initial_game(&options)?;
    if options.command == "replay" {
        if options.json {
            println!("{}", state_json(&game, 0, None, 0));
        } else {
            println!("{}", game.position());
        }
    }
    for (i, &mv) in options.moves.iter().enumerate() {
        let outcome = game.play(mv)?;
        if options.command == "replay" {
            if options.json {
                println!("{}", state_json(&game, i + 1, Some(mv), outcome.captures()));
            } else {
                println!(
                    "\n{mv}: captures {}\n{}",
                    outcome.captures(),
                    game.position()
                );
            }
        }
    }
    match options.command.as_str() {
        "board" => {
            if options.json {
                println!("{}", state_json(&game, options.moves.len(), None, 0));
            } else {
                println!("{}", game.position());
                if let Ok(shark) = SharkPosition::from_position(game.position()) {
                    println!("Shark: {shark}");
                }
            }
        }
        "analyze" => print_analysis(&analyze(&game, &options)?, &game, options.json),
        "play" => play(&mut game, &options)?,
        _ => {}
    }
    if let Some(path) = &options.save {
        save(&game, path)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shark: {error}");
            ExitCode::FAILURE
        }
    }
}
