# Exact corner symmetry in playing search

The default searcher now identifies positions under the eight board symmetries
and the independent swap of each corner's two external edges. It also explores
only one of those two cuts when both are available. This is an exact game
equivalence, not a frontier estimate or a rule forcing the player to capture.

```sh
cargo build --release
./target/release/shark analyze --size 3 --tt-mb 2 \
  --nodes 20000000 --time-ms 5000 --no-dual-bounds --json
```

The later [dual-bound policy](dual-bounds.md) further improves default cold
solving. The figures below isolate corner symmetry with bound joining disabled;
the `corner_bench` default feature keeps it disabled on both profiles.

This bounded local calibration proves the empty 3×3 game's future margin **−3**
with opening `AB`, without loading a tablebase. With corner folding disabled,
the same 2 MiB searcher remained unproved at 100 million nodes. No full 5×5
solve or enumeration was launched.

Use `--no-corner-symmetry` or `Searcher::with_corner_symmetry(false)` for
comparisons. `--corner-symmetry` explicitly enables the default behavior.
JSON reports `corner_symmetry` and `corner_pruned`. The latter counts duplicate
candidates omitted at expanded board nodes; preparing a zero-work fallback does
not increment it. Table hits remain part of `table_hits`.

## Why the equivalence preserves values and moves

In strings-and-coins form, both external edges of a corner box connect the same
coin to ground. Exchanging their labels preserves every subsequent cut, capture
count and extra turn. It also preserves already completed boxes. When both are
available, either initial cut is noncapturing and has an isomorphic child, so
retaining one preserves the optimal value and a realizable optimal action.
An available edge is never removed when its partner has already been drawn.
The same equivalence appears in the Symmetries section of
[Barker and Korf, *Solving Dots-And-Boxes*](https://content.jbarker.net/papers/Barker_Korf_Dots_And_Boxes.pdf).

The four pairs are disjoint on boards of side at least two. Together with D4
they form a group of 128 label permutations. One-box boards retain their D4
handling because their corner pairs overlap. This restriction loses potential
cache equivalences, not correctness; existing endgame solvers handle them.

Canonicalization needs only eight candidates: normalize each corner pair in
every D4 orientation and choose the minimum physical mask. The optimized code
folds the input once, then transforms it using the existing D4 byte lookups.
Odd quarter turns exchange horizontal and vertical corner labels; a tiny
precomputed mask corrects the transformed singleton corners. Corner permutation
and correction tables add fixed data, with no per-node allocation or additional
position table.

A seven-bit tag records the D4 orientation and four output corner swaps.
Canonical best moves are mapped through its inverse before returning to the
caller. A cached preferred edge that belongs to a duplicate pair is redirected
to the retained edge for move ordering. Principal variations use the same move
mapping at each physical child.

Search keys remain full physical masks in 64-bit table slots, separate from the
component solver's bit-63 namespace. Collisions still require full-key equality
and otherwise replace an entry. Proven future margins remain independent of
scores and player identity. The experimental playout evaluator also receives
a common corner representative so its deterministic samples agree on merged
positions. Monte Carlo's separate tree retains its prior D4 policy.

## Counts and measurements

`tools/count_corner_orbits.py` applies Burnside's lemma by counting cycles of
the label permutations. It never enumerates positions or solves a game:

```sh
python3 tools/count_corner_orbits.py --all-sizes
```

| Boxes per side | D4 raw-mask orbits | D4 plus corner raw-mask orbits |
| --- | ---: | ---: |
| 1 | 6 | 6 |
| 2 | 570 | 213 |
| 3 | 2,102,800 | 667,884 |
| 4 | 137,440,395,520 | 43,487,649,984 |
| 5 | 144,115,190,626,000,896 | 45,598,947,963,574,272 |

These are raw edge-mask orbit counts, **not** the native capture-normalized
graph census. Existing persistent graph keys already merge these ground-edge
swaps. Their row counts, disk formats, storage bounds and full-solve ETA remain
unchanged. A bounded transposition table does not store all of these orbits.

Cold 3×3 searches use neutral horizons, the current exact oracles/prefixes,
natural ordering, no tactical extension and a 2 MiB table. Both receive
100 million nodes and a cooperative ten-second cap:

| Profile | Result | Visited nodes | Completed depth | Analysis seconds |
| --- | --- | ---: | ---: | ---: |
| D4 only | Unproved; zero estimate | 100,000,000 | 13 | 6.572 |
| D4 plus corners | Exact −3; opening `AB` | 11,377,741 | 18 | 0.797 |

Separate one-node probes of the previously verified 3×3 pack confirm both the
root value and the opening's child value. On empty 2×2, complete proof work
falls from 3,135 nodes to 1,428 with the same value +2 and an optimal opening.
Local timings are machine-dependent and exclude searcher construction.

The balanced benchmark adds sixteen seeded 5×5 positions with 40, 28, 24 and
20 edges left. Two passes reverse profile order, with a fresh 2 MiB searcher
and a one-million-node cap per analysis. Across 36 searches per profile, both
prove 26 values, with all complete values agreeing. Aggregate analysis times
are 0.7038 seconds / 0.6866 seconds without/with corners. Several opening cases
hit the node cap; those estimates are not full-game values.

```sh
cargo run --release -p shark-engine --example corner_bench -- \
  --nodes 1000000 --tt-mb 2 --repeats 2
cargo run --release -p shark-engine --example arena -- \
  --candidate corners --pairs 64 --seed 18000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate corners --pairs 64 --seed 18000 --nodes 1000000 --time-ms 10
```

The paired arena keeps every previous exact reduction enabled on both sides,
disables center ordering and tactical extensions, and changes only corner
symmetry. Each side receives a 2 MiB table; no tablebases are loaded.
Both 128-game sets finish 64/64 without draws. Mean candidate margins are zero
at fixed nodes and −0.03125 under time caps. These comparisons do not establish
an overall playing-strength advantage or a rating. Default integration is based
on the exact equivalence and the improvement in cold proof work.

## Validation and limits

Tests exhaust every 2×2 mask to verify that a folded key never conflates
different full graphs, and that each pruned cut has the same capture count and
canonical child graph as its retained cut. The 213 / 570 key counts match the
independent permutation calculation. Combined D4/corner maps are tested as
bijections preserving captures on sizes 1..5.

Independent full-score minimax checks all 2×2 masks and both players under
zero, tiny and ordinary caches. Cached optimal moves are recovered across
corner swaps, rotations, score allocations and players on a small 5×5 ending;
the reused full proof takes two nodes with one cache hit. Principal-variation
moves are checked against that reference. Tests also check playout invariance,
tactical-horizon values under pruning, and CLI budget/fallback behavior.

Commands, source digests, raw inputs/results, reference-pack digest and limits
are retained in the local measurement record.
Strong general 5×5 play, a counted native full-board reduced space and the
production full-solve pipeline remain unfinished.
