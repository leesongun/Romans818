# Exact capture prefixes

The default searcher now removes optimal capture prefixes before branching or
evaluating a horizon. The persistent graph census can use the same reduction
with `--capture-prefixes`. Both preserve the final control decision; neither
unconditionally takes every available box.

## Reduction and score semantics

Follow a path from a coin of degree one through coins of degree two. When it
ends at ground or a junction, keep the last two coins. When it ends at another
degree-one coin, keep the last four. Shorter paths that cannot offer the
corresponding handout can be collected. Repeat until no such prefix remains.
The two/four thresholds follow the chain preprocessing described by
[Barker and Korf, section “Chains”](https://ojs.aaai.org/index.php/AAAI/article/view/8144/8002).

Every removed move captures at least one box and retains the current player.
If normalization collects `p` boxes and leaves core `C`, then:

```text
V(input) = p + V(C)
```

The core still contains the handout, junction, and noncapturing alternatives.
For a parent action collecting `c` boxes, followed by a child prefix of `p`:

```text
c > 0:  candidate = c + p + V(core)
c = 0:  candidate = -p - V(core)
```

Transitions to the same core with different turn effects or score offsets
cannot be merged. A regression tests take-all and handout actions that reach
one core with opposite perspectives.

This also fixes a subtle junction case. Committing to an entire opened
five-path's take/handout policy before resolving a competing junction capture
can predict `+3` instead of the correct `+5`. Prefix normalization removes four
safe boxes, leaves the decision available, and lets the opened-ending oracle
prove the residual `+1`. The default player solves this case in two nodes at
depth zero. The original oracle alone correctly declines to prove that root.

Search uses fixed physical box labels and updates degrees locally, avoiding
graph reconstruction at every captured edge. It shifts alpha/beta bounds by
the exact gain and retains the remaining search depth. An unresolved core
remains an estimate. `--no-capture-prefixes` disables this search reduction for
comparisons; it does not reinterpret a supplied normalized table.

Persistent normalization first fully canonicalizes its input, then removes
prefixes, then canonicalizes the core. The two labelings share one branch
budget. This makes the chosen normal form reproducible even when arbitrary
input labels could choose different equally optimal prefixes. Incomplete
labeling is never persisted. `GraphProbe` reports the full original value and
an action in the **input** graph, with the prefix gain restored; physical move
mapping uses that input order.

## Measured small solves, 2026-10-24

| Source | Stored cores | Attempted cuts | File bytes | Opening margin |
| --- | ---: | ---: | ---: | ---: |
| 2×2, plain isomorphism | 192 | 917 | 1,349 | +2 |
| 2×2, capture prefixes | 94 | 506 | 692 | +2 |
| 3×3, rooted normalized DAG | 53,559 | 710,902 | 622,864 | −3 |
| 3×3, after full coverage repair | 53,604 | See coverage audit | 623,404 | −3 |

The rooted 3×3 enumeration took 2.543 seconds locally; enumeration, solving,
verification, and saving took 5.252 seconds. These are small in-memory jobs,
not representative full-5×5 throughput measurements.

**A complete normalized root DAG need not cover every physical position.**
Moves removed by optimal prefix dominance can lead to otherwise valid raw
positions with a different normal form. The opening proof does not require
storing every such position. A 10,000-query sample found one missing query.

The bounded `coverage` example can add a complete exact subgame proof for a
missing query, merge it with the existing exact table, and verify the union
before atomic publication. Overlapping entries must agree. It never publishes
a partially enumerated repair. The exhaustive 3×3 sweep checked all
**16,777,216 edge masks**. One missing subgame introduced 45 additional cores;
all queries then had a value and legal recommended action. Loading took 1.414
seconds and the audit, repair, final verification, and save took 47.592 seconds.
This is a coverage audit plus normalized Bellman verification, not an independent
unreduced minimax of all 3×3 states.

```sh
cargo build --release
./target/release/shark tablebase census --size 3 --capture-prefixes \
  --max-states 200000 --max-transitions 4000000 --time-ms 10000 \
  --output .build/prefix3.r818gt --json
cargo run --release -p shark-engine --example coverage -- \
  .build/prefix3.r818gt --size 3 --exhaustive --time-ms 120000 \
  --repair .build/prefix3-complete.r818gt
./target/release/shark analyze --size 3 \
  --reduced-table .build/prefix3-complete.r818gt --depth 0 --nodes 1 --json
```

The coverage tool refuses exhaustive boards larger than 3×3 before loading a
table. Random sampling is capped at 100,000 queries and never certifies complete
coverage. The total time cap cannot exceed 120 seconds. Repair has cumulative
state/move budgets; a failed or incomplete repair leaves its destination intact.
The repaired 3×3 file's SHA-256 is
`55563cf9841ec6f28f1f7b7a5c1c09ff7745cc6d1c7de7a302197727f23c093b`.
The local measurement record ties
counts and bounded playing comparisons to their artifacts.

## Verification and practical limits

Tests compare the reduction and first actions against independent full-score
minimax for every 2×2 edge mask, and plain graph minimax for every valid graph
with at most four coins. Longer half-open paths, four-box loop handouts,
junctions, random 5×5 tails, arbitrary relabelings, cache collisions, budgeted
proofs, and score allocations have additional checks. The physical kernel is
compared with the graph kernel over all 2×2 masks and sampled larger boards.
Packed tests reject unreduced records, missing dependencies, false scores even
with valid checksums, and inconsistent policy/version headers.

These results establish a tested reduction and complete small-board lookup
coverage. The [external graph store](graph-store.md) now supplies a transactional
frontier/index and restart cursors through a full small-board solve. The full
5×5 reduced count, compact sharded index, scalable coverage, and representative
storage/worker measurements remain unfinished.
The small-board ratio cannot justify a months-long full-board runtime estimate.
