# Playing strength and exact capture control

The CLI's default player remains bounded alpha–beta with neutral evaluation at
unresolved horizons. It also has an exact oracle for recognized opened endings
and optimal capture-prefix reductions that preserve handout choices. Exact
component search also handles short-chain/path/loop endings within the same
work and table budgets.
Default corner symmetry now merges equivalent external-edge labels and removes
duplicate cuts. [Cold small-board measurements](corner-symmetry.md) show improved
proof work; additional paired sets finish 64/64 at fixed nodes and 64/64 under
time caps. They do not establish stronger general play.
The default [dual-bound cache](dual-bounds.md) retains proved lower/upper
information at the same memory capacity. At that milestone, cold 3×3 proof work fell from
11,377,741 to 8,491,289 nodes, but mixed-case timing is slightly worse and paired
sets finish 64/64 at fixed nodes and 66/62 under time caps. This improves a
solving case without establishing a general playing-strength advantage.
Default [principal variation search](native-engine.md#principal-variation-search)
now lowers that cold proof from 8,491,289 to 5,088,368 nodes. It preserves
the exact value and legal-move semantics; broader games still do not establish
strong general play.
Default [proved all-box cutoffs](material-bounds.md) now close a search when a
winning move reaches the physical maximum remaining margin. They modestly
reduce exact proof work and can certify a shallow result despite estimated
alternatives. Their 192-game fixed-node holdout splits 96/96 and timed holdout
splits 97/95, with near-zero mean margins; these also do not establish stronger
general play.
Experimental evaluators and Monte Carlo search are library/arena tools;
their measurements do not justify replacing the default player yet. Competitive
opening/midgame strength remains an unfinished project requirement.

## What the default engine now proves

```sh
./target/release/shark analyze --load examples/handout.r818 --depth 0 --nodes 1 --json
./target/release/shark analyze --load examples/five-chains.r818 BA --depth 0 --nodes 1 --json
```

The first result is the exact `BK` handout, future margin `+3`; the second is
an opened five-chain ending, future margin `+9`. Both are proved in one node
without a score database, rather than expanding their full capture trees.

The oracle recognizes isolated opened paths and a fully recognized residual
game. A half-open path can hand out two boxes; a path with two capturable ends
and no ground exit can hand out four. If `n` boxes remain in that path and `R`
is the residual mover-relative value, the choices are:

```text
take all:       n + R
keep control:  n - 2*k - R     (when k boxes can be handed out)
```

The handout policy first captures down to `k`, then makes the required
noncapturing cut. The final child position is the same under both policies,
with opposite player perspective. This is the standard control idea described
by [Allcock, section 2](https://arxiv.org/html/1811.10747v2) and the chain
preprocessing in [Barker and Korf](https://ojs.aaai.org/index.php/AAAI/article/view/8144/8002).

The implementation rejects unresolved junctions and competing captures that
could change the control decision. Removing an isolated component cannot
resolve a separate junction, so a degree-above-two precheck quickly rejects
positions outside the oracle's scope. Short opened components with only
capturing moves can be collected; unresolved short **unopened** components
remain ordinary search positions.

This distinction matters. A regression position combines an opened five-box
path with a pendant capture at a junction. Collecting that other box exposes a
new long chain. Prematurely deciding the five-path's complete take/handout
policy predicts `+3`, while independent minimax gives `+5`. The opened-ending
oracle correctly declines to prove that root. The later capture-prefix kernel
removes only four safe boxes and proves the residual `+1`, giving `+5` in two
nodes at depth zero. It retains the decision that the premature reduction lost.
The tests include that case and all 256 small residual configurations with
four different opened-path shapes on the 5×5 board.

`endgame::evaluate_opened` exposes the exact structural result. The default
searcher counts these recognitions in `chain_hits`. `with_capture_oracle(false)`
exists for controlled comparisons. The experimental `with_chain_reduction(true)`
also applies compound capture policies when a residual value is only estimated;
it propagates that lack of proof and is not the default search configuration.
Exact reductions may resolve longer forced sequences at an explicit depth of
zero. Unresolved estimates never acquire `exact: true` from these transformations.

## Paired-game measurements

The arena generates an eight-safe-move opening from each seed, then plays two
games from that identical position with the candidate's side swapped. Each side
has a 2 MiB search/table budget. The baseline is the previous neutral alpha–beta
player with the new capture oracle disabled. Prefix reductions are explicitly
disabled for both players in this oracle comparison. No tablebases are loaded.

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate oracle --pairs 16 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate oracle --pairs 16 --seed 9000 --nodes 1000000 --time-ms 10
```

Local release results measured on 2026-10-24:

| Budget and opening seeds | Oracle wins / baseline wins | Mean oracle margin | Analysis seconds, oracle / baseline |
| --- | ---: | ---: | ---: |
| 10,000 nodes/move; seeds 818–833 | 19 / 13 | +1.9375 | 0.5794 / 0.6343 |
| 10 ms and at most 1,000,000 nodes/move; seeds 9000–9015 | 19 / 13 | +1.9375 | 4.1179 / 4.2966 |

There were no draws in either 32-game set. The latter uses separate opening
seeds and a time cap; positive time limits are cooperative. The timings include
per-root cache preparation, while construction of each player's geometry and
table happens before its game. Results with time limits can vary by machine
and scheduling. These are modest positive measurements against one predecessor,
not an established rating or evidence of Shark-level play. A 32-game set is too
small to establish a general strength advantage.

Reports are saved in ignored `.build/arena-capture-oracle-nodes.json` and
`.build/arena-capture-oracle-holdout-time.json`. Historical JSON field names
`strategic`, `strategic_wins`, and `mean_strategic_margin` refer to the selected
candidate, identified by `candidate`; `neutral` refers to the baseline.

## Capture-prefix comparison

The prefix candidate compares against the previous default **with** its
opened-ending oracle. Both use neutral horizon evaluation and no experimental
compound policies. Only the candidate uses optimal capture prefixes. This
isolates their effect from the earlier oracle change:

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate prefix --pairs 16 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate prefix --pairs 16 --seed 9000 --nodes 1000000 --time-ms 10
```

| Budget and opening seeds | Prefix wins / baseline wins | Mean prefix margin | Analysis seconds, prefix / baseline |
| --- | ---: | ---: | ---: |
| 10,000 nodes/move; seeds 818–833 | 22 / 10 | +4.25 | 0.3677 / 0.5835 |
| 10 ms and at most 1,000,000 nodes/move; seeds 9000–9015 | 18 / 14 | +2.4375 | 3.7041 / 4.1624 |

There were no draws. The fixed-node run used 3,916,752 candidate nodes versus
4,742,042 baseline nodes across the games. These remain small comparisons
against one predecessor, with machine-dependent time results; they establish
neither a rating nor strong general opening play.

The initial graph-rebuilding implementation won at equal nodes but lost 12/20
under the time cap. Replacing that work with local physical degree updates
preserved the fixed-node results and improved the time comparison. The exact
prefix kernel is now enabled by default; `--no-capture-prefixes` can disable it.
The [normalization notes](capture-normalization.md) describe its correctness
checks and the persistent graph implementation. Final reports are in ignored
`.build/arena-prefix-fast-nodes.json` and
`.build/arena-prefix-fast-holdout-time.json`, with summaries in the
local measurement record.

## Short-chain and component search

The new default [component solver](component-endings.md) is a lossless search
abstraction for positions whose live boxes all have degree at most two. It
retains every edge-cut outcome, including unopened short chains and competing
captures. It uses injective multiset ranks in the existing bounded table.
Locally maintained junction masks avoid running the recognizer in ordinary
opening/midgame positions.

A targeted benchmark uses a 25-box mixed-chain fixture plus 16 seeded
degree-two endings on 5×5 boards. Each side gets a fresh 2 MiB table; only the
candidate enables component solving. No databases are loaded.

```sh
cargo run --release -p shark-engine --example component_bench
cargo run --release -p shark-engine --example component_bench -- --nodes 1000
```

| Nodes per position | Exact proofs, candidate / baseline | Total visited nodes, candidate / baseline | Analysis seconds, candidate / baseline |
| --- | ---: | ---: | ---: |
| 100,000 | 17 / 17 | 19,348 / 291,722 | 0.00251 / 0.08055 |
| 1,000 | 10 / 2 | 12,800 / 16,245 | 0.00107 / 0.00372 |

All complete values agree. At the larger cap, aggregate work falls about 15×;
this is a targeted ending result, not a whole-game speedup. The very short
local timings exclude geometry/table construction and are machine-dependent.

The paired arena compares against the previous default with both its opened
oracle and capture prefixes enabled. Both players use neutral horizons and
locally maintained junction masks, isolating the component solver's effect:

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate components --pairs 32 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate components --pairs 32 --seed 9000 --nodes 1000000 --time-ms 10
```

| Budget and opening seeds | Component wins / baseline wins | Mean component margin | Analysis seconds, component / baseline |
| --- | ---: | ---: | ---: |
| 10,000 nodes/move; seeds 818–849 | 32 / 32 | +0.03125 | 0.6766 / 0.6694 |
| 10 ms, at most 1,000,000 nodes/move; seeds 9000–9031 | 33 / 31 | 0 | 7.1264 / 7.1220 |

Neither set had draws. Each contains 64 games with paired starts and swapped
sides. The timed result is cooperative and scheduling-dependent. These results
do not establish an overall playing-strength advantage. The default addition
is justified by exact component proofs and reduced ending work; strong general
opening/midgame play remains unfinished. The
local measurement record includes
commands, raw results, source digests and the proof/budget comparisons.

## Principal variation search

The arena's `pvs` candidate compares against the preceding default with the
same opened-ending oracle, capture prefixes, component solver, corner folding,
dual-bound cache and neutral horizons. Only PVS differs. Both sides have 2 MiB
tables. `--candidate identity` uses that same plain-window profile on both sides;
a 16-pair control split 16/16, with opposite margins for each paired start.
Historical candidates retain their original feature controls. Unused Monte
Carlo trees are no longer allocated for alpha–beta comparisons.

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate pvs --pairs 64 --seed 62000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate pvs --pairs 64 --seed 64000 --nodes 1000000 --time-ms 10
```

The initial 64-game development sets scored 33/31 at fixed nodes and 36/28
under 10 ms caps. Subsequent predeclared holdouts used disjoint seed ranges:

| Start and budget | Games | PVS / plain wins | Mean PVS margin |
| --- | ---: | ---: | ---: |
| Eight safe moves; 10,000 nodes; seeds 62000/63000, 64 pairs per range | 256 | 130 / 126 | +0.296875 |
| Eight safe moves; 10 ms plus 1,000,000 nodes; seeds 64000/65000 | 256 | 140 / 116 | +0.4765625 |
| Twenty safe moves; 10,000 nodes; seeds 68000–68031 | 64 | 35 / 29 | +0.96875 |
| Twenty safe moves; 10 ms plus 1,000,000 nodes; seeds 69000–69031 | 64 | 31 / 33 | 0 |
| Empty board repeated; 100,000 nodes | 64 | 32 / 32 | 0 |
| Empty board repeated; 50 ms plus 1,000,000 nodes | 64 | 32 / 32 | 0 |

There were no draws. For each of the four eight-move holdout sets, the 95%
pair-bootstrap interval for mean box margin includes zero. The later-start
fixed-node interval touches zero and the timed interval straddles it. Intervals
resample whole opening pairs, preserving side swaps; they describe only this
opponent, start generator and budgets. Empty-board runs repeat one position,
so their games are not independent opening samples. Timed trajectories depend
on scheduling and cooperative limits. No rating or general strength gain is
established by these results.

The adoption is justified by verified exact-search work. Alternating fresh-table
profiles reproduce the 3×3 opening value −3 with 5,088,368 versus 8,491,289
nodes, about 40% fewer. Across sixteen bounded 5×5 cases, both prove twelve at
100,000 nodes. In the final four-repeat set, aggregate visits are 1,699,672 versus
1,711,460, while measured search time is 0.3779 versus 0.3673 seconds. That small
timing cost is retained; these short, machine-dependent observations establish
neither a general penalty nor an across-the-board speed gain. The exact oracles and
unproved neutral frontier remain the same. This improves search efficiency,
while stronger general opening/midgame evaluation remains unfinished. The
local record retains commands,
source hashes, separate seed/budget reports, intervals and validation scope.
No full 5×5 solve or census was launched.

Validation passes 211 workspace release tests and 98 debug checks: the complete
87-test engine suite and 11 CLI command cases. This includes uncached independent
horizons, retained-proof behavior, capture/handout windows, geometric/topology
cache modes, budget/cancellation stops, default/on/off CLI controls and the
existing rule, normalization and exact-source regressions. Clippy and formatting
pass. The debug scope is explicit; a new full workspace debug run is not claimed.

## Calibrated root ordering

The [root-ordering modes](root-ordering.md) use the calibrated model to rank
root moves inside existing priority groups, while keeping neutral horizons.
The 640 varied-opening holdouts per mode give 165/155 fixed-node and 158/162
timed results for rounded hints; fine hints give 194/126 and 169/151. Each mode
uses separate seed sets against the same current baseline profile, so these
totals do not directly rank the variants. Timed mean gains remain inconclusive.
Repeated empty-board games favor rounded hints under the tested 50 ms cap,
while fine hints lose three boxes on average at 100,000 nodes. Those repeats
supply no independent opening sample.

Both modes are explicit experimental CLI/library choices; natural remains the
default. Auxiliary probes count in the node budget, and the model cannot
certify a value. Both modes retain the exact 3×3 proof and independently
checked move, but fine ordering increases proof visits on that cold case.
This is a useful optional search hint, not established general strength or a
production-solving speedup.

## Experiments that did not become defaults

The [calibrated linear evaluator](linear-evaluation.md) fits exact small-board
graph values with separate training/validation/test graph groups. Held-out 3×3
prediction error falls from 2.845 boxes for zero to 1.105, but the frozen model
loses the 640 varied-opening 5×5 holdout games: 133/187 at equal nodes and
124/196 under time caps, against the current PVS/oracle player. All six paired
margin intervals are negative. It remains a library/arena experiment; the CLI
keeps neutral horizons. Small-board prediction accuracy has not established
transfer to a stronger full-board player.

The [frontier-search experiments](frontier-search.md) add bounded tactical
extensions and optional center-first ordering, with independent horizon/proof
checks. A seven-box junction ending now proves +3 at depth zero with an
eight-ply extension, but broader playing results do not justify changing the
default. In additional 128-game sets, two-ply extensions score 66/62 at fixed
nodes (mean −0.3125 boxes) and 67/61 under time caps (mean +0.375). Center
ordering scores 64/64 at fixed nodes and 52/76 under time caps. All controls
remain opt-in; the linked record retains development and additional comparisons.

The comparison harness prevented several plausible changes from being promoted
without evidence. These earlier bounded runs used the same paired-start method:

| Experimental candidate | Games won / lost | Budget | Decision |
| --- | ---: | --- | --- |
| Partial-chain control/parity estimate | 6 / 10 | 10,000 nodes/move | Removed |
| Compound chains at the horizon | 8 / 24 | 10,000 nodes/move | Library option |
| Alpha–beta with playout evaluation | 2 / 14 | 10 ms, 100,000 nodes/move | Library experiment |
| Latest tested UCT/late alpha–beta hybrid | 1 / 15 | 10 ms, 100,000 nodes/move | Arena experiment |

The hybrid run uses a 1 MiB Monte Carlo tree before 18 remaining edges and a
1 MiB alpha–beta table afterward, with a 2 MiB baseline. The latest recorded
variant uses progressive widening and a fading tactical prior. Earlier UCT
variants also lost their comparisons; a 100 ms test of an earlier widening
variant won only one of eight games. These configurations and their budgets
differ, so the rows are not a rating comparison between experiments. Their
common conclusion is that none demonstrated a reason to replace the default.

The first compound-chain prototype failed independent correctness checks and
was corrected before default integration. Its arena report is explicitly marked
invalid in `.build/arena-chain-rejected.json`; it is not strength evidence.

## Experimental Monte Carlo implementation

`MonteCarlo` is a separate bounded library player, based on the tree-selection
idea in [Kocsis and Szepesvári](https://aima.cs.berkeley.edu/~russell/classes/cs294/s11/readings/Kocsis%2BSzepesvari%3A2006.pdf).
It backs up future margins with the capture/extra-turn rule, expands geometric
duplicates once per parent, gradually widens the action set, and uses randomized
safe/capture/small-sacrifice playouts. Its tactical prior fades with visits;
it does not delete legal sacrifices or handouts.

The tree uses a caller-selected byte budget with flat nodes and sibling links.
Geometry and fixed search/rollout stacks are additional. Node/time/cancellation
budgets include rollout positions. There is also an explicit simulation cap
(10,000 by default). Tree exhaustion returns `memory_limit`; exhausted samples
return `simulation_limit`. Both retain a legal recommendation and an estimate.

An exact leaf can come from terminal play or recognized closed/opened endings.
An internal node becomes proved only after all distinct legal children have
proofs, or after a proved child attains the physical maximum of all remaining
boxes. Sample means and confidence scores cannot certify a game. The default
CLI still uses `Searcher`; Monte Carlo has not been integrated into its play
flow or production persistent-data path.

Tests solve every one-box state, check every claimed proof and optimal action
across all 2×2 masks under several budgets/depths against separate full-score
minimax, and exercise memory, simulation, node, time, cancellation, terminal,
and control-changing handout cases. These establish tested correctness and
resource behavior, not competitive playing strength.

## Remaining work

Exact capture prefixes now have score-aware persistent normalization, including
a complete 3×3 root proof and a separate exhaustive coverage/repair audit.
Further strategic reductions need equally explicit value/control semantics.
Exact component search now supplies broader late-game proofs, including short
chains, without a heuristic control estimate.
General opening play still needs broader, reproducible strength evidence.
The [disk graph index](graph-store.md) now supplies verified exact leaves and
transactional small-board solving. Native sharding, packed workers and consumed
transport cleanup now work at small scale. Large-data calibration, production
coordination and stronger general play remain unfinished, as recorded in the
[scope audit](solver-status.md).
No full 5×5 solve was run.
