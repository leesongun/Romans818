# The native engine

## Design choices

The new Rust implementation replaces the earlier scratchpad. Its primary board
is 5×5 boxes, with smaller square boards supported for play and verification.
The original Java source remains an independent reference, rather than a
required runtime or a specification for every internal implementation choice.

`Position` is a small, copyable state with private fields: board size, a drawn-edge
mask, two scores, and the player to move. Horizontal edges are indexed in
row-major order before vertical edges. Import checks reject out-of-board bits,
invalid sizes and players, and score totals that disagree with completed boxes.
These are structural checks; arbitrary imported positions do not carry proof
of a historical move sequence.

`Move` stores grid coordinates, so move identity does not depend on bit indexing
or board size. Both historical notations are accepted at input boundaries.
`SharkPosition` converts the 60 native edges to the original 24/16/20-bit
remaining-edge vectors. The native kernel does not depend on that partition.

`Game` owns played and redo history separately from `Position`. Failed moves do
not clear redo. New valid branches do. Loading a record validates the entire
played and pending sequence before a new game can replace the current one.

The rules/search crate has no third-party Rust dependencies, unsafe blocks,
mutable global game state, server calls, or external score-file requirements.
The CLI also links the separate `shark-store` crate and its redb disk index.

## Search values and proof status

Let `V(E)` be the future box margin for the player to move when `E` is the set
of drawn edges. Scores already earned and the identity of that player do not
affect this value. For a move capturing `c` boxes:

```text
c > 0:  candidate = c + V(child)   # same player moves again
c = 0:  candidate = -V(child)      # turn passes
V(E) = max(candidate)
```

The current score margin is added only when reporting a projected final result.
This avoids storing history-dependent ownership in the search table. All
8,192 combinations of 2×2 edge masks and players are checked against a separate
full-score minimax, including whether each recommended move is optimal.

Search uses iterative deepening in edges, alpha–beta bounds, capture/safety
move ordering, and canonical positions under the eight square symmetries plus
the independent external-edge swap at each corner. Equivalent corner cuts
are explored once. Canonical best moves are transformed back through both
symmetries into the caller's orientation. Byte
lookup tables implement symmetry without a large position-index database.
The [corner notes](corner-symmetry.md) explain move recovery, correctness and
bounded proof/playing comparisons. `--no-corner-symmetry` disables this default
reduction.

Transposition storage has a caller-selected byte budget, rounded down to a
power-of-two entry count. Full 64-bit keys are checked on lookup, so collisions
cause replacement rather than score reuse. The budget covers the table. D4
byte lookup tables use at most 128 KiB; the geometry's fixed box/move/corner
arrays and the small recursive working stack are additional.

The default [dual-bound policy](dual-bounds.md) intersects two full-game bounds
for the same complete key. Meeting lower/upper bounds certify the value while
retaining the lower-bound move witness. Approximate or mixed-provenance reports
retain single-report replacement; they never certify a value by coincidence.
Packed provenance and an additional signed upper byte preserve the previous
16-byte geometric/component and 56-byte topology capacities. Conflicting
proved reports return an error without replacing the old row.
`--no-dual-bounds` selects the preceding replacement policy.

An optional graph cache (`--topology-edges N`, default 0) identifies positions
under arbitrary permutations of unclaimed boxes and disconnected components.
It stores full 384-bit graph keys with canonical actions mapped back to legal
physical moves. Its storage shares the selected transposition-table budget.
Bounded labeling can miss an isomorphism but cannot conflate different games.
Small benchmarks reduced nodes while increasing CPU time, so geometric caching
remains the default. [Graph tables](graph-tables.md) explain the separate direct
enumerator and verified portable exact values.

A depth-limited leaf defaults to a neutral future estimate of zero, unless
an exact endgame applies. Experimental tactical, playout and
[calibrated linear](linear-evaluation.md) evaluators remain library options;
paired tests did not justify making them the playing default.
[Calibrated root ordering](root-ordering.md) is a separate opt-in: model
predictions only order moves at unresolved quiet roots, consume node/time
budgets and never enter game scores or proof bounds. `--root-order
natural|rounded|fine` applies to analysis, play and hints; natural is the default.
The current default gives basic tactical opening/midgame play and is
deliberately conservative about claims of strength. A horizon-bound value is
never advertised as a solved score. Proof status propagates with bound
provenance, including table-based window narrowing. Only full-game bounds survive
a new root; horizon entries are discarded. Proven values can therefore be reused
across players and score allocations safely.

The returned analysis is the last fully completed iteration. Interrupting a
deeper iteration cannot overwrite that result. A zero node/time budget or an
already-set cancellation token returns a legal ordered fallback without claiming
an exact value. Terminal positions have no best move. Cancellation and node
limits are checked at each node; elapsed time is checked every 256 nodes, so
positive time limits are cooperative rather than hard real-time deadlines.
Reported elapsed time measures search, excluding geometry/table setup.

## Principal variation search

Principal variation search is enabled by default. The first candidate uses the
current alpha–beta window; later candidates first use `[alpha, alpha+1]`.
A scout that cannot improve alpha needs no exact value. A scout reaching beta
already supplies the cutoff. An improvement strictly inside the original window
is searched again with that window before its value is accepted. This follows
the minimal-window approach described by
[Marsland, Reinefeld and Schaeffer, section 2](https://webdocs.cs.ualberta.ca/~tony/OldPapers/ai87.pdf).

For a capture of `c` boxes, child windows shift to `[alpha-c, beta-c]` because
the same player continues. A noncapturing cut reverses the window to
`[-beta, -alpha]`. Both scouts and re-searches keep every legal action, including
handouts, subject to the existing exact symmetry reductions. They consume the
same node/time/cancellation budget. An interrupted iteration retains the last
completed recommendation.

Narrow windows do not turn estimates into proofs. Heuristic leaves remain
unproved, and only full-game bounds participate in the existing dual-bound
joins. Independent checks cover every 2×2 mask/both players and all subpositions
of a nine-edge 5×5 junction ending, including capture and handout choices.
Fixed-horizon tests use no retained proof table: an exact child cached from a
previous root can legitimately improve the estimate beyond a pure horizon.

`--no-pvs` selects ordinary alpha–beta windows; `--pvs` enables scouting.
The library builder is `with_principal_variation_search(bool)`. JSON identifies
`principal_variation_search`, `scout_searches` and `scout_researches`. The latter
two count attempted child searches, including an attempt interrupted before
its first visit; actual visits are already included in `nodes`. Cache entry
capacities remain 16/56 bytes and the selected table-byte budget is unchanged.

With all-box cutoffs disabled and a fresh 2 MiB table, the 3×3 opening proof visits 5,088,368 nodes rather
than 8,491,289, with the same value −3. Small mixed 5×5 cases show little overall
work change. [Paired games](playing-strength.md#principal-variation-search)
remain insufficient to establish a general strength advantage. The persistent
census/worker recurrence and disk formats are unchanged; this does not supply a
full-board count or revised full-solve ETA. The
local measurement record separates
prototype, holdout, final-build and validation evidence.

## Proved all-box cutoffs

The default search also uses the [remaining-box maximum](material-bounds.md).
If `n` boxes remain and an improving move supplies a fully proved lower value
of `+n`, the search can certify that value and retain the winning move without
exploring other alternatives. A proved lower cache bound with a witness can
close the same proof. Upper-only reports and estimates cannot trigger it;
strict improvement over alpha protects against earlier unproved window bounds.

`--no-material-bounds` disables this shortcut for comparisons.
`with_material_bounds(bool)` is the library control, and JSON reports
`material_bounds`, `material_cutoffs` and `material_cache_hits`. Ordinary search
and exact component search both maintain the remaining-box count through
captures. The existing node/time/cancellation and table budgets apply.
This changes no persistent enumeration, worker recurrence or disk format.

## Exact chains and loops

An exact leaf applies when every remaining box has exactly two missing edges
and each connected component is either a chain of at least three boxes with two
boundary exits or an even loop of at least four boxes.

For an opened component of length `n`, the responder may take all its boxes or
keep control by leaving `k` boxes: two for a chain, four for a loop. For the
unopened remainder `R`, the opener evaluates the worse of:

```text
take all:      -n - V(R)
keep control:  2*k - n + V(R)
```

The opener chooses the component maximizing that result. A subset dynamic
program is tiny here: at most eight qualifying components fit in 25 boxes.
The underlying endgame model is described in
[Allcock, Best play in Dots & Boxes endgames, section 2](https://arxiv.org/html/1811.10747v2).
Tests compare mixed chains and loops against the unreduced move tree and check
a capture-declining handout directly. Five unopened five-chains are solved in a
single search node with future margin `-9` for the opener.

The default engine also recognizes opened paths with available captures when
all remaining components can be proved through the same model. An opened path
with one ground exit can leave a two-box handout; a path with no ground can
leave four boxes. The current mover compares `n + V(R)` with
`n - 2*k - V(R)` when a handout is available. If keeping control is best, it
captures down to the handout size, then recommends the noncapturing cut.
`endgame::evaluate_opened` exposes this result separately from unopened components.

The fast long-chain formulas reject short unopened chains and competing
captures that could change control. An independent regression caught a
premature reduction in which a capture at a junction exposed a new long chain.
The opened-ending oracle leaves that root unproved. The default capture-prefix
kernel instead removes only safe boxes, then proves the residual; this case
now solves in two nodes. It retains the last two/four-box control decision,
shifts bounds by the exact capture gain, and keeps the remaining search depth.
`--no-capture-prefixes` disables it for comparisons. See
[capture normalization](capture-normalization.md) for persistent score offsets
and exhaustive small-board verification. Default CLI tests prove both
the `BK` handout and an opened five-chain endgame in one node at depth zero.
See [playing-strength evidence](playing-strength.md) for the restrictions,
experimental compound search, and paired measurements.

The default [component solver](component-endings.md) handles the broader class
where every live box has at most two missing edges. It searches every distinct
cut of a path/loop multiset, including unopened one- and two-chains, internal
openings, multiple captures and handouts. Its injective identities share the
existing bounded search table. Abstract nodes consume the same work limits;
an interrupted proof stays unresolved. As with the faster exact oracles, this
work can prove a position beyond the explicit board-search depth, including at
depth zero. `--no-component-endings` disables it. Degree-three/four junctions
remain ordinary board-search positions.

At unresolved control decisions, general search includes noncapturing
alternatives when captures exist. Only verified optimal prefixes bypass those
alternatives; ordinary capture-first move ordering does not force a capture.

## Interfaces

Optional [tactical frontier search](frontier-search.md) extends horizons with
captures or no safe moves while retaining every legal handout/sacrifice.
`--quiescence-plies N` accepts 0..60 (default zero); extended nodes share the
ordinary work budgets and do not turn estimates into proofs. The main and
remaining extension depths are distinguished in the transposition cache.
`--move-order natural|center` chooses move ordering, defaulting to natural.
Both controls remain opt-in because paired-game evidence did not justify a
new default. The broader junction example proves +3 at explicit depth zero
with an eight-ply extension.

The `shark` CLI supports `board`, `replay`, `analyze`, and `play`. The interactive
game handles full computer turns, hints, history, undo/redo, and native game
files. File replacement happens only after the complete new record has been
written to a temporary file in the destination directory.

`replay --json` writes JSON lines. Each state includes `ply`, normalized `move`,
`captures`, `size`, hexadecimal `drawn`, `scores`, `to_move`, `turns`, and
`completed_boxes`. On 5×5 boards it also includes the original hexadecimal
`core`, `corner`, and `edge` vectors. `turns` counts noncapturing moves in the
recorded history; an imported initial position has no earlier turn history.

`analyze --json` emits `best_move`, mover-relative `future_margin`, player-0
`projected_margin`, `exact`, completed `depth`, `nodes`, `elapsed_ms`, `stop`,
`table_hits`, `endgame_hits`, `tablebase_hits`, `reduced_hits`, `topology_nodes`,
`topology_hits`, `topology_branches`, `topology_truncated`, `table_bytes`, and `pv`.
It also identifies `search_method`, `move_ordering`, `evaluation`, `heuristic_leaves`,
`quiescence_plies`, `quiescence_nodes`, `corner_symmetry`, `corner_pruned`,
`dual_bounds`, `bound_merges`, `dual_hits`, `chain_hits`,
`component_nodes`, `component_hits`,
`prefix_hits`, `prefix_boxes`, `playout_nodes`, and `simulations`. Prefix counts
include successful normalized-table queries that restore captures. Component
nodes/hits are included in total nodes/table hits. The CLI currently uses alpha–beta; the
experimental library Monte Carlo player reports its greatest sampled tree
depth, whereas alpha–beta reports its last fully completed depth. A principal variation can
be partial; it stops when a suitable cached continuation is unavailable.
Interactive play retains the searcher across turns and hints; packed graph
tables are loaded and fully verified once when play starts. Changing board size
rebuilds the size-specific searcher before replacing the game.

Native `.r818` records are versioned UTF-8 text:

```text
romans818 1
size 5
position 000000000000000 0 0 0
moves AB BA CB BC
redo AD
```

The position fields are the initial drawn-edge mask in hex, score 0, score 1,
and player to move. Move lines use normalized Shark notation. The `redo` line is
in the order moves would be replayed. Unknown versions, malformed fields,
illegal moves, invalid pending moves, and unexpected trailing data are rejected.
This native format does not claim compatibility with Shark's four-line game
files, Java serialization, opening books, or score database slices.

## Validation and remaining work

The committed Java-derived fixtures cover 16 full games and all notation
conversions. The live comparison tool covers 64 deterministic games by default,
checking every intermediate state with both input notations. Ordinary Cargo
tests use the committed fixtures and need no JDK.

Additional tests cover every 2×2 edge state and both players, arbitrary scores
and turns on 5×5 endings, zero-sized and collision-heavy transposition tables,
symmetry and move inverses, budgeted proof claims, cancellation, strategic
handouts, and terminal file behavior. The benchmark example reports deterministic
work counts plus machine-dependent timing for representative positions.

The engine now also has a [persistent raw tablebase backend](tablebases.md) and
[exact graph reduction/tables](graph-tables.md), including bounded generation,
validation, and exact search leaves. They do not
restore Shark's large compressed tablebase or establish equivalent opening/
midgame strength. Next priorities are stronger frontier evaluation, strategic
value reductions, compact sharded storage, and representative performance measurement.
The [external graph store](graph-store.md) now runs a disk frontier, exact solve,
and checkpointed verification without retaining the whole DAG in memory.
`ExactGraphSource` connects verified graph values to search without introducing
a database dependency in the rules/search crate. Disk errors propagate instead
of becoming exact or estimated cache hits; missing coverage falls back to search.
The [immutable graph pack](graph-packs.md) adds compact cached keys, a disk block
index, and shared read-only files. `--graph-pack` selects it for play/analysis.
Closed lower-layer packs can be validated from an unfinished solving database;
an uncovered source position does not acquire an exact value from that snapshot.
`status-store` reports the solved prefix that can be exported.
The [compact mutable index](position-store.md) stores ranked physical board
representatives and score bytes. Hashes select buckets; every match is checked
against a fully reconstructed canonical graph. `--position-store` connects
completed verified indexes to the same exact search interface.
Both mutable indexes publish the same immutable packs. The physical-representative
index uses a bounded external merge sort, including solved-prefix publication;
sort runs never require all keys or all run descriptors in memory.
The [sharded publisher](sharded-packs.md) sorts one edge/hash partition at a time
into immutable parts. Its paged catalog verifies dependencies across files;
`--graph-shards` supplies exact search leaves with separate memory and open-file
limits. [Portable layer jobs](graph-workers.md) now use those shared inputs in
separate solver processes. Ordered ingestion commits scores, cursor and replay
receipts together; final independent verification still gates exact lookup.
A bounded local coordinator resumes completed jobs. Incremental catalogs share
old parts and verify appended rows against the union. [Recovery](worker-recovery.md)
retains the census and a committed verifier prefix, invalidates later scores
through a durable solve epoch, and rejects earlier jobs. Workers can reuse
closed immutable snapshots without consulting old parent scores. The separate
[mutable sharded index](mutable-shards.md) now runs serial census/solve/verification
with aggregate cache and per-file caps. A durable redo journal fences partial
cross-file batches; `--mutable-shards` supplies completed verified search leaves.
[Direct publication](mutable-publication.md) now supplies the same standard
packs and incrementally shared catalogs, with epoch fences and no single-file
index copy. [Native packed workers](native-workers.md) now share preparation
and use receipt-linked cross-file redo for ingestion. The local coordinator
can select this backend. Its consumed worker files now use the same receipt-backed
retirement protocol; source/receipt cleanup and distributed coordination remain
unfinished.
The local runner now defaults to [packed volumes](packed-jobs.md). Workers
checkpoint score chunks and task CRCs transactionally, and source ingestion
resumes both task receipts and volume cursors. Coarse tasks can span multiple
bounded commands. Each worker volume has one result database; there are no
individual task files in this path. Result database capacity and page overhead
are additional to score payload bytes and need representative measurement.
New packed packages use [checkpointed preparation](preparation.md). Rank and
index-copy checkpoints preserve validated input across quota stops and crashes;
only sealed immutable volumes enter the published manifest prefix. The source
can ingest that prefix while later volumes are still being prepared. A bound
source/census/epoch anchor prevents unsafe cursor or configuration changes.
The [full-solve estimate](solve-estimate.md) and [scope audit](solver-status.md)
explain why the full objective is still active. Historical networking and GUI
components can be replaced with modern interfaces around this library.
