# Romans818

Romans818 aims to revive and modernize **The Shark**, William Fraser's Dots and
Boxes engine. The original engine's algorithms and useful capabilities are the
starting point. The native implementation uses a fresh design and can improve
on the original rather than reproduce its architecture or historical services.

For the exact solver, reproducible checks and checkpoint recovery, see the
[Cloud handoff](HANDOFF.md).

## Current state

- The original Java distribution is a separate local reference. The Rust
  workspace includes the checked-in differential fixtures and adapter.
- `engine/` is the new, dependency-free Rust library: validated rules, game
  history, Shark position conversion, exact closed/opened chain endings and
  short-chain/path/loop component search, capture
  prefixes that preserve handouts, and bounded
  iterative-deepening search with board/corner symmetry and transposition caching. It also
  builds resumable raw disk tablebases and exact portable graph tables for
  small boards/endgames, reusable across physical board sizes.
- `cli/` builds `shark`, a terminal playing and analysis application with JSON
  output and versioned game records.
- `store/` provides a transactional disk graph frontier, exact solver,
  resumable verifier, compact physical-representative indexes in single-file
  and mutable sharded layouts, and cached graph
  values for playing/analysis.
- `tools/shark_reference.py` builds and exercises the original Java engine
  offline, without starting its GUI, contacting its server, or loading score
  databases.
- [The engine notes](docs/shark-engine.md) map the original implementation and
  distinguish recovered behavior from work still to do.
- [The native design](docs/native-engine.md) explains score conventions, search
  guarantees, record formats, and remaining work.
- [Disk tablebases](docs/tablebases.md) cover persistent analysis, worker tasks,
  verification, and search integration.
- [Graph reduction and tables](docs/graph-tables.md) describe the new exact
  state representation, direct quotient enumeration, and measured tradeoffs.
- [Playing-strength experiments](docs/playing-strength.md) record paired-game
  measurements, exact capture control, and the experimental players.
- [Exact component endings](docs/component-endings.md) retain all short-chain,
  capture and handout choices while sharing work across equivalent paths.
- [Corner symmetry](docs/corner-symmetry.md) adds exact search equivalences and
  duplicate-cut pruning, with bounded cold-solving and playing comparisons.
- [Dual cache bounds](docs/dual-bounds.md) retain proved lower/upper information
  and the correct move witness without increasing cache entry sizes.
- [Principal variation search](docs/native-engine.md#principal-variation-search)
  reduces exact search work through bounded scouts and verified re-searches.
- [Proved all-box cutoffs](docs/material-bounds.md) stop once a winning move
  reaches the physical score maximum, while keeping estimates unproved.
- [Frontier search](docs/frontier-search.md) adds optional tactical extensions
  and records why those and center ordering have not replaced the default player.
- [Calibrated evaluation](docs/linear-evaluation.md) separates small-board
  prediction accuracy from measured 5×5 playing strength.
- [Calibrated root ordering](docs/root-ordering.md) offers budgeted model hints
  while keeping neutral horizons and the natural default.
- [Capture normalization](docs/capture-normalization.md) explains score offsets,
  optimal prefixes, and the fully audited 3×3 table.
- [The external graph store](docs/graph-store.md) covers disk indexing,
  transactional checkpoints, budgets, and the bounded 3×3 calibration.
- [Compact graph packs](docs/graph-packs.md) cover immutable cached values,
  concurrent readers, and publishing solved lower prefixes.
- [Compact mutable indexing](docs/position-store.md) retains ranked physical
  representatives and resolves every hash collision with full graph identities.
- [Mutable graph shards](docs/mutable-shards.md) split the serial census and
  solve across files, with bounded caches, file caps and cross-file redo recovery.
- [Publication from mutable shards](docs/mutable-publication.md) streams full
  packs and incrementally shared catalogs directly from that index.
- [Native worker integration](docs/native-workers.md) connects resumable packed
  preparation, independent workers and atomic receipt/source commits to it.
- [Immutable graph shards](docs/sharded-packs.md) bound publication scratch by
  partition size and share globally verified values through a paged catalog.
- [Graph worker jobs](docs/graph-workers.md) provide independent solver processes,
  transactional result ingestion, and a bounded resumable local coordinator.
- [Incremental publication](docs/incremental-shards.md) reuses immutable lower
  parts and verifies appended layers against their combined catalog.
- [Worker recovery](docs/worker-recovery.md) retains the census and verified
  prefix, fences earlier jobs, and can reuse published immutable inputs.
- [Packed tasks](docs/packed-jobs.md) share bounded input volumes and checkpoint
  worker results within tasks, avoiding one input/result file per task.
- [Resumable preparation](docs/preparation.md) checkpoints ranks and index
  copies, and lets workers consume sealed volumes before a layer is finished.
- [Completed preparation checkpoints](docs/completed-preparation.md) retain
  replay metadata in 1,040 bytes per layer after preparation finishes.
- [Worker artifact retirement](docs/job-retirement.md) removes consumed
  transport files through durable receipts and resumable cleanup markers.
- [Full-solve estimates](docs/solve-estimate.md) distinguish measured small jobs
  from the unimplemented compressed full-game pipeline.
- [Ideal census frontiers](docs/census-frontiers.md) measure why ending-search
  gains alone do not establish a smaller persistent full-board census.

The main legacy configuration is **5×5 boxes, 6×6 dots, and 60 edges**. Its
`size = 3` refers to the 3×3 interior, not the full board. The native default is
5×5 boxes; square boards from 1×1 through 5×5 are supported. The earlier Rust
scratchpad has been replaced.

## Play and analyze

The native engine needs Rust 1.85 or later and does not require Java, a server,
or existing score databases. The rules/search library has no third-party
dependencies; the CLI's separate storage crate uses redb.

```sh
cargo build --release
./target/release/shark play --time-ms 500
./target/release/shark replay --json AB BA CB BC
./target/release/shark analyze --size 2 --unlimited --json
./target/release/shark analyze --time-ms 1000 --nodes 1000000 AB BA

# A complete small graph table; no full 5×5 solve.
./target/release/shark tablebase census --size 2 --capture-prefixes --output small.r818gt --json
./target/release/shark tablebase verify-graph small.r818gt
./target/release/shark analyze --size 2 --reduced-table small.r818gt --depth 0 --nodes 1 --json

# An external index with durable frontier/solve/verification checkpoints.
mkdir -p .build
./target/release/shark tablebase build-store .build/small.r818db --size 2 --cache-mb 1
./target/release/shark analyze --size 2 --graph-store .build/small.r818db --depth 0 --nodes 1 --json
./target/release/shark tablebase pack-store .build/small.r818db --output .build/small.r818gp
./target/release/shark analyze --size 2 --graph-pack .build/small.r818gp --depth 0 --nodes 1 --json

# A smaller mutable index; scores and graph identities remain exact.
./target/release/shark tablebase build-position-store .build/small-position.r818db --size 2 --cache-mb 1
./target/release/shark analyze --size 2 --position-store .build/small-position.r818db --depth 0 --nodes 1 --json
./target/release/shark tablebase pack-position-store .build/small-position.r818db \
  --output .build/small-position.r818gp --sort-mb 1 --scratch-mb 16

# A sharded mutable census/solve; repeat build to resume a bounded call.
./target/release/shark tablebase build-mutable-shards .build/mutable2 \
  --size 2 --partition-bits 2 --cache-mb 5 --open-shards 4
./target/release/shark analyze --size 2 --mutable-shards .build/mutable2 \
  --tb-cache-mb 5 --shard-open-parts 4 --depth 0 --nodes 1 --json

# Physical parts with a shared catalog and independent cache/handle limits.
./target/release/shark tablebase shard-position-store .build/small-position.r818db \
  --output .build/small-position.r818gs --shard-bits 2 --scratch-mb 1
./target/release/shark analyze --size 2 --graph-shards .build/small-position.r818gs \
  --tb-cache-mb 1 --shard-open-parts 1 --depth 0 --nodes 1 --json

# Complete the small game through separate worker processes and final verification.
python3 tools/graph_workers.py --work-dir .build/workers2 --size 2 --workers 2
```

Terminal play defaults to human player 0. Use `--human 1` to move second or
`--human both` to enter moves for either side. Commands include `hint`, `go`
(play a full computer turn), `undo`, `redo`, `history`, `save FILE`, `load FILE`,
`new [SIZE]`, and `quit`. Undo, redo, and load pause automatic replies until the
next move or `go` command.

Both Shark (`AB`) and Little Golem (`haa`) notation are accepted in either case.
Saved `.r818` records preserve the initial position, played moves, and redo
history. For example:

```sh
./target/release/shark board AB BA CB BC --save example.r818
./target/release/shark analyze --load example.r818 --json
./target/release/shark board --shark ffffff:fff0:fffff --scores 0,1 --turn 1
```

Analysis reports a future box margin for the player to move and a projected
final margin for player 0. **`exact: true` certifies a solved position.** Search
that reaches a resource or depth limit returns its last completed iteration as
an estimate and always supplies a legal fallback move when moves remain.
Opening and midgame evaluation is currently basic; this is an initial native
engine, and Shark's full playing strength has not been recovered yet.

The [example positions](examples/README.md) demonstrate an optimal two-box
handout and 25-box endgames with long and short chains.

## Validate and benchmark

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run --release -p shark-engine --example bench
cargo run --release -p shark-engine --example arena -- --candidate oracle --pairs 4
```

The Rust tests include checked-in traces from the original Java engine, every
2×2 edge configuration with both players to move, independent full-score
minimax comparisons, symmetry and cache checks, control-changing handouts,
resource limits, and terminal save/load behavior. They run without Java.
Graph tests additionally compare arbitrary vertex relabelings, complete small
quotient values/actions, cross-board reuse, and corrupt packed tables with
both incorrect and valid checksums.

For fresh differential validation, provide the original `SharkSrc/` tree and a JDK:

```sh
python3 tools/compare_reference.py --games 64
python3 tools/compare_reference.py --java-home /path/to/jdk --games 64
```

This compares every intermediate state across 64 deterministic full games and
all 60 notation conversions. To regenerate the committed trace fixtures, add
`--write-fixtures engine/tests/fixtures`; the first 16 games are saved.

## Run the reference

Supply the original `SharkSrc/` tree separately before running the adapter.
Use Python 3 and a JDK with support for `javac --release 8` (verified with JDK 17).
Set `JAVA_HOME`, put the JDK on `PATH`, or pass `--java-home` explicitly:

```sh
python3 tools/shark_reference.py smoke
python3 tools/shark_reference.py replay AB BA CB BC
python3 tools/shark_reference.py --java-home /path/to/jdk replay AB BA CB BC
```

`smoke` compares the original engine against an independent geometric rules
model over deterministic complete games, including captures, extra turns,
position encoding, undo/redo, invalid moves, and game-file round trips.

`replay` emits one JSON object for the initial position and each accepted move.
It exposes Shark's original `core`, `corner`, and `edge` vectors, scores, and
player to move. These traces provide a comparison point for a future native
implementation. Shark notation uses two letters identifying an edge on the
interleaved board grid: `AB` is the top-left horizontal edge, `BA` the top-left
vertical edge.

Build products go into `.build/shark-reference/`. The tool does not download a
JDK or change the original source. To compile without running a check:

```sh
python3 tools/shark_reference.py build
```

## Next work

The next engine work is stronger opening/midgame evaluation and a production
pipeline for a feasible complete 5×5 solve. Graph isomorphism now provides an
exact reduction beyond board symmetry; 4,096 raw 2×2 states become 192 graph
identities, or 94 cores with exact capture prefixes. A normalized 3×3 table
proves the opening value −3; after coverage repair, 53,604 cores cover every
one of its 16,777,216 edge masks. These small-board ratios do not predict
full-board feasibility.
The packed-table census remains an in-memory tool. A separate disk index now
reproduces the 3×3 rooted solve with a 1 MiB cache and transactional restart
cursors. A native sharded index now bounds individual database files and resumes
cross-file commits. Stronger reductions, broader playing strength, and
representative large-scale calibration still need work. The [completion audit](docs/solver-status.md)
preserves the full objective and records the remaining requirements.

Immutable packs compress that rooted 3×3 result to 365,981 bytes, support multiple
reader processes, and can publish verified lower layers before the source
opening is solved. Physical publication shards now use a globally closed catalog
and a bounded cache independent of open-file limits. Portable layer jobs and a
bounded local coordinator now support parallel solving with ordered transactional
ingestion. Incremental catalogs avoid rewriting old parts, and opt-in retirement
removes consumed worker inputs/results for both source backends. Native shards
share packed preparation, worker ingestion and the local coordinator.
Source-data retirement, unused-generation collection
and distributed coordination remain unfinished.

The score databases, generated maps, and opening books referenced by the old
application are not included in this checkout. The Java harness validates rules
and encoding; search is checked independently against plain minimax and exact
endgame cases. These checks do not establish playing-strength parity with Shark.
