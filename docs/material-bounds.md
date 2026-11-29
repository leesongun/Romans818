# Proved all-box cutoffs

The in-memory search can stop when one proved move wins every unclaimed box.
If `n` boxes remain, every future mover-relative margin lies in `[-n, +n]`.
A move proved to achieve at least `+n` therefore certifies the exact value
`+n`, even if earlier alternatives reached heuristic leaves. The chosen move
is retained as the winning witness.

`Searcher::with_material_bounds(bool)` controls this shortcut. The CLI uses
`--material-bounds` and `--no-material-bounds` for analysis, play and hints
through its common searcher factory. It is enabled by default.

```sh
./target/release/shark analyze --size 3 --tt-mb 2 --unlimited --nodes 20000000 --json
./target/release/shark analyze --size 3 --tt-mb 2 --unlimited --nodes 20000000 --no-material-bounds --json
```

## Proof conditions

The child must supply a fully proved bound and improve the current alpha.
In the parent's perspective, that improvement supplies an exact value or a
lower bound. Reaching the physical maximum then closes the proof without
searching other alternatives or repeating an improving PVS scout.

The strict improvement check matters: a fully proved bound is not always an
exact value. If an earlier estimate raised alpha to `+n`, a later upper-only
report of `+n` does not prove that its move wins all boxes. The regression suite
injects precisely this situation on the empty 2×2 board, whose true value is
`+2`, and checks that a guessed `+4` cannot manufacture a proof.

A cached, fully proved lower bound of `+n` can also become exact, provided it
has a move witness. Existing exact cache rows are reused normally. Estimated
bounds and upper-only cache reports never receive this promotion. Geometric
and topology caches preserve the witness through their existing action maps.

Search carries the live-box count with its edge/threat/junction state. Ordinary
captures, exact prefixes and compound chain policies subtract their captured
boxes; noncapturing cuts retain the count. Debug builds check it against the
physical board at every ordinary visit. Exact abstract component search uses
the same bound and capture accounting. The count is determined by the board,
so it adds no cache-key dimension and changes no cache entry capacity.

JSON reports `material_bounds`, `material_cutoffs` and `material_cache_hits`.
The latter counts promotions from proved lower cache bounds and is a subset
of all cutoffs. Both counters include attempted work in an interrupted deeper
iteration and reset for each analysis. The recommendation and proof status
still come from the last completed iteration. Heuristic maxima retain their
estimate status; node, time and cancellation budgets still apply.

## Validation and scope

Independent absolute-score minimax checks every 2×2 mask and both players,
with plain/PVS search, zero/geometric/topology caches and optional exact
oracles. All 128 subsets of a seven-edge 5×5 ladder check extra turns, captures
and control choices. A shallow ladder case proves `+6` through one winning
move while the same search without the cutoff remains an estimate.
Additional cases exercise heuristic maxima, cache witnesses, warm exact rows,
counter resets and node/time/cancellation interruptions.

All 230 workspace release tests and 16 focused debug checks pass, with workspace
Clippy warnings denied and formatting checked. The original Java sources and
independent reference pack retain their prior hashes.

## Measurements, 2026-10-26

With a fresh 2 MiB table, the complete 3×3 opening proof falls from 5,088,368
to 5,060,556 visits, a 0.55% reduction. Both configurations return −3 and `AB`;
the recommended action is checked against the independent reference pack.
The enabled run records 4,709 all-box cutoffs. Repeated cost controls include
the preceding archived executable and the current executable with the feature
disabled; timings overlap, so these results do not establish a general speedup.

The mixed-short/long-chain fixture drops from 498 to 478 visits. Other existing
small endings are unchanged. The shipped [ladder example](../examples/README.md#proving-every-remaining-box)
shows the proof-status improvement at depth one: nine visits produce an
estimate without the bound, while three visits certify the same +6 with it.

The arena's `material` profile compares the shortcut on/off with PVS, neutral
horizons, exact endings/prefixes/components, corner symmetry, dual bounds and
2 MiB caches on both sides. `material-identity` enables it on both sides and
splits 4/4, with identical paired work and opposite margins. Historical arena
profiles explicitly disable it; the prior rounded-root fixed-node pilot still
reproduces every game and visit counter.

| Varied-opening holdout budget | Games | Enabled / disabled wins | Mean enabled margin |
| --- | ---: | ---: | ---: |
| 10,000 nodes/move | 192 | 96 / 96 | +0.02083 |
| 10 ms with 1,000,000-node cap | 192 | 97 / 95 | +0.03125 |

Each budget combines independent eight-move and twenty-move opening sets;
each pair swaps sides from an identical start. The whole-pair bootstrap
intervals include zero. Additional eight-game sets repeat the single empty
board, split 4/4 under both node and timed budgets, and are kept separate.
The small pilots and every per-set result are retained in the
local measurement record. These games
do not establish stronger general play. The shortcut remains enabled for its
exact proof benefit, with modest measured solving savings.

This is an in-memory search bound. It does not change persistent graph
identity, census, worker recurrence, verification or disk formats. Bounded
playing results and small-board proof savings do not supply a native full-board
count or a revised full-solve ETA. No complete 5×5 solve or census is launched.
