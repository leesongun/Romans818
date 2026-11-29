# Tactical frontier search and move-ordering experiments

The engine can now extend a search horizon through tactical positions. This
is an **opt-in** analysis tool. The default player keeps neutral horizon
evaluation, natural move ordering and no tactical extension: broader paired
games did not demonstrate a sufficient reason to replace that configuration.

```sh
cargo build --release
./target/release/shark analyze --load examples/three-arms.r818 \
  --depth 0 --quiescence-plies 8 --nodes 10000 --tt-mb 2 --json
```

The fixture has seven live boxes, nine missing edges and a degree-three
junction. Every legal move gives the opponent a capture. The extended search
proves future margin **+3**, with `CF` an optimal move, in 44 visited nodes.
With `--quiescence-plies 0`, the same depth-zero request returns an estimate.
With two tactical plies it recommends `CF` and estimates +3 in 40 nodes, but
still reports `exact: false`: a matching number alone is not a proof. A CLI
regression checks this distinction explicitly.
This is a bounded ending proof, not a full 5×5 solve.

## Extension rule and proof status

At an explicit board-search depth of zero, a node extends if its remaining
tactical allowance is positive and either:

- A capture is available.
- No safe move exists. Here a safe move captures nothing and creates no new
  capturable box.

The extension considers **every legal move**, including noncapturing handouts,
sacrifices and moves elsewhere on the board. It does not assume that taking an
entire chain is optimal. A capturing cut keeps the player perspective and adds
the captured boxes; a noncapturing cut reverses perspective, as in ordinary
search. An extended edge consumes one tactical ply. Verified capture prefixes
and exact structural oracles still apply before this test.

At a quiet node, or when the tactical allowance reaches zero, the configured
horizon evaluator supplies an estimate. Such a leaf always has `full = false`.
Any proof claim still requires full-game bounds through the search; an
extension limit, sample, or guessed score cannot certify a position. If a
node/time/cancellation limit interrupts an iteration, the engine keeps the
last completed iteration or its legal ordered fallback.

The cache depth encodes both the main and remaining tactical depths. A shallow
extension cannot satisfy a request for a deeper one. Both depths are part of
the cache-depth comparison, while only full-game bounds
survive a new root. The existing byte budget sizes the tables after the entry
layout is known. All extended visits consume the same node/time/cancellation
budgets as ordinary visits; time limits remain cooperative.

`--quiescence-plies N` accepts 0..60, with zero disabling the extension. The
library builder is `Searcher::with_quiescence_limit(N)`. JSON reports
`quiescence_plies` and `quiescence_nodes`; the latter counts actual board-node
expansions beyond the explicit depth and is included in total `nodes`.
`completed_depth`/JSON `depth` continues to report the completed explicit
depth. Consequently a depth-zero request can spend substantial work on the
extension and exact component solvers. Keep a work budget when using it.

## Move ordering

`--move-order natural|center` and `Searcher::with_center_ordering(bool)` select
between the default ordering and a center-first experiment. Both try captures
before quiet moves and sacrifices; cached preferred moves take precedence.
Natural ordering also discourages creating two-sided boxes, then uses edge
indices. Center ordering treats safe moves equally and orders them by squared
distance from the board center. A small fixed geometry array supplies the
distances, avoiding a distance calculation during each sort. No move is pruned.
JSON identifies the selected `move_ordering` even on a zero-work fallback.

The center-first experiment follows the quiet-move ordering described by
[Barker and Korf, *Solving Dots-And-Boxes*, Move Ordering](https://content.jbarker.net/papers/Barker_Korf_Dots_And_Boxes.pdf).
Their complete-solver results do not establish a playing-strength advantage
for this engine's bounded neutral-horizon searches. The measurements below
evaluate our implementation directly.

## Correctness and bounded playing comparisons

Tests check every 2×2 mask against independent absolute-score horizon minimax
at several explicit/tactical depths, with capture-prefix, opened and component
oracles disabled to isolate the extension. The existing closed-chain oracle's
recognized states are evaluated through independent full minimax in that
reference. Complete claims and optimal actions are checked independently.
All 512 subpositions of the nine-edge junction fixture agree with full-score
minimax, including zero, tiny and shared topology caches. Resource, cancellation,
safe-move classification and CLI tests cover interruption and quiet horizons.
Full-game 2×2 tests now exercise both move orderings and both players.

The arena compares each candidate against the previous default, with neutral
evaluation, exact capture prefixes, opened-ending and component solvers, and
2 MiB tables. Only the selected extension/order differs. No tablebases are
loaded. Each seed generates eight safe moves, followed by two games with the
candidate's side swapped.

Development observations, 16 pairs / 32 games each:

| Candidate | Fixed 10,000 nodes: wins/losses; mean margin | 10 ms: wins/losses; mean margin |
| --- | ---: | ---: |
| Eight-ply extension | 13/19; −0.8125 | 17/15; −0.25 |
| Two-ply extension | 16/16; −0.0625 | 18/14; +0.25 |
| Center ordering | 16/16; −1 | 18/14; +0.1875 |

Fixed-node seeds are 818–833; timed seeds are 9000–9015. The time cap also has
a 1,000,000-node ceiling. A preliminary radius-only tie-break, which retained
the natural two-sided-box penalty, scored 15/17 (mean −0.3125) and 17/15
(mean zero). The final center policy treats safe moves equally. Both sets of
observations are retained in the record; neither is evidence for promotion.

Additional 64-pair comparisons, seeds 18000–18063 / 128 games per row:

| Candidate | Budget | Wins/losses | Mean margin |
| --- | --- | ---: | ---: |
| Two-ply extension | 10,000 nodes/move | 66/62 | −0.3125 |
| Two-ply extension | 10 ms/move | 67/61 | +0.375 |
| Center ordering | 10,000 nodes/move | 64/64 | 0 |
| Center ordering | 10 ms/move | 52/76 | −0.71875 |

No draws occurred. These are controlled comparisons against one predecessor,
with reused starts across policies and machine-dependent cooperative time caps.
The two-ply results are mixed and small; center ordering loses its larger timed
comparison. Both controls remain opt-in. This work extends exact tactical
analysis and records rejected playing hypotheses; it does not establish stronger
general opening/midgame play or a rating.

Reproduce the larger comparisons with:

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate quiescence --quiescence-plies 2 --pairs 64 --seed 18000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate quiescence --quiescence-plies 2 --pairs 64 --seed 18000 --nodes 1000000 --time-ms 10
cargo run --release -p shark-engine --example arena -- \
  --candidate center --pairs 64 --seed 18000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate center --pairs 64 --seed 18000 --nodes 1000000 --time-ms 10
```

The local measurement record retains
commands, raw paired games, implementation distinctions and validation results.
The persistent census/worker/verifier recurrence and all disk formats remain
unchanged. No full 5×5 solve or enumeration was launched, and these playing
rates do not supply a full-solve ETA.
