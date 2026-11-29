# Calibrated root move ordering

The engine has two experimental root-ordering modes. Both keep neutral horizon
values and the usual exact reductions. Natural ordering remains the default:
the playing results depend on the starting positions and search budget.

```sh
./target/release/shark analyze --root-order fine --unlimited --nodes 10000 --tt-mb 2 --json
./target/release/shark play --root-order rounded --time-ms 50 --tt-mb 2
```

`--root-order natural|rounded|fine` also applies to interactive hints and newly
created games through the common searcher factory. `RootOrdering` and
`Searcher::with_root_ordering` provide the same choice in the library.

## Search contract

At an unresolved quiet root containing degree-three/four boxes, the searcher
estimates each distinct legal child once. It negates that child's mover-relative
estimate because a quiet root has no capturing move. The hints break ties inside
the existing priority groups; cached preferred moves, capture/safety priorities
and optional center ordering retain precedence. No new legal move is removed.

The hints use the existing [3×3-calibrated model](linear-evaluation.md).
`rounded` uses its integer, parity-correct margin estimate. `fine` preserves
fractional differences at 1/256-box precision. The model's greedy capture policy
can miss handouts; neither output is a bound. Predictions never enter search
scores or cache bounds, and cannot certify a result. The CLI continues to report
`evaluation: "neutral"` in all three modes.

Each auxiliary prediction consumes one visit from the same node budget as
ordinary search. Time and cancellation checks apply between predictions. JSON
reports `root_ordering` and `root_order_evaluations`; the latter is already
included in `nodes`, separate from ordinary `heuristic_leaves`. Each analysis
restarts its root hints, which are reused across iterative deepening. There are
at most 60 predictions, or 56 on an empty 5×5 board with corner folding enabled.

Cheap ending, exact-source and cache checks precede hint preparation. Capturable
roots and roots without junctions do not request predictions. An interruption
during preparation discards the partial hints and retains the last completed
iteration or legal fallback. Small node budgets can therefore expire before
the hints become useful. Proven warm-cache results do not need model work.

## Playing evidence

Both variants were frozen before their holdouts, with no coefficient fitting
on game results. The arena uses current PVS, opened endings, capture prefixes,
component search, corner folding, dual bounds and 2 MiB tables on both sides.
Only root ordering differs; auxiliary predictions are charged to the candidate's
node budget. Paired identical starts swap candidate sides. Each variant has six
varied-opening sets totaling 640 games, with independent seed ranges across
variants. These are comparisons against one current player, not a general rating.
These measurements precede proved all-box cutoffs; the historical arena profiles
explicitly disable that later shortcut on both sides to preserve this comparison.

| Root mode | Budget | Games won / lost | Mean candidate margin |
| --- | --- | ---: | ---: |
| Rounded | 10,000 nodes/move | 165 / 155 | +0.49375 |
| Rounded | 10 ms and 1,000,000-node cap | 158 / 162 | +0.0125 |
| Fine | 10,000 nodes/move | 194 / 126 | +1.3625 |
| Fine | 10 ms and 1,000,000-node cap | 169 / 151 | +0.25 |

The starts use eight or twenty safe opening moves. The record retains every
set and its whole-pair bootstrap interval. Fine ordering improves these fixed-node
games, but the timed results do not establish a reliable advantage. The two
variants use different seed sets, so their totals do not directly rank them. Rounded
ordering's initial 10/6 fixed-node pilot did not establish the broader gain its
small sample suggested.

Additional tests repeat the single empty-board start, so they are reported
separately and supply no independent opening sample:

| Root mode | Budget | Games won / lost | Mean candidate margin |
| --- | --- | ---: | ---: |
| Rounded | 100,000 nodes/move | 32 / 32 | +1 |
| Rounded | 50 ms and 1,000,000-node cap | 64 / 0 | +2.75 |
| Fine | 100,000 nodes/move | 32 / 32 | −3 |
| Fine | 50 ms and 1,000,000-node cap | 32 / 32 | −0.28125 |

The rounded mode's success on that timed standard start and fine mode's weaker
empty-board results are both retained. Neither is a reason to extrapolate to
all openings or budgets. Timing-dependent choices can vary with scheduling.
The default remains natural rather than selecting a mode from these experiments.

The final shared interface reproduces both prototypes' fixed-node pilot games
and visit counters exactly. Its identical-player control splits 4/4, with
opposite paired margins. Frozen prototype code/binaries and final measurements
are distinguished in the local record.

## Exact search and limits

With a fresh 2 MiB cache and all-box cutoffs disabled, the complete 3×3 opening proof uses 5,088,368 visits
in natural mode, 5,088,388 in rounded mode and 5,545,597 in fine mode. All prove
−3, recommend `AB`, and have their action checked independently against the
reference pack. The additional visits in fine mode show why a playing result
cannot establish a solving speedup. Rounded mode adds twenty root predictions
on this case without changing the search trajectory.

Tests compare both modes with independent full-score minimax on every 2×2 mask
and player, and all 128 subsets of a seven-edge 5×5 ladder ending. They cover
plain/PVS search, zero/geometric/topology caches, independent uncached horizons,
warm proofs before predictions, one preparation per root, counter resets,
node/time/cancellation stops and unproved bounded openings. CLI tests cover
defaults, both modes, malformed arguments, exact/estimated output and interactive
hints. The finer model priorities also preserve range and cache symmetries.

Final validation passes all 94 engine and 12 CLI command release tests, plus
four focused root-ordering and one CLI debug test. Workspace Clippy with
warnings denied and formatting checks pass. A new full workspace test run is
not claimed; persistent storage/coordinator code is unchanged in this turn.

These in-memory hints do not change the persistent graph identity, census,
worker recurrence, verifier or disk formats. No full 5×5 solve or census is run;
the full-solve count, storage scenarios and ETA uncertainty are unchanged.
