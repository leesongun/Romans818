# Romans818 Cloud handoff

This snapshot contains the Rust replacement for The Shark, the `shark` CLI,
the persistent exact solver, and the worker coordinator. It includes the tests,
deterministic rules fixtures and example game records needed to reproduce the
bounded checks below. The public snapshot was prepared on 2026-11-29 KST.

The full target is **5×5 boxes on 6×6 dots**, with 60 edges. Player 0 opens.
Players draw one undrawn edge per move. Completing one or two boxes awards them
to the mover, who plays again. The player with more boxes after the last edge
wins. In the native CLI `--size 5` means five boxes per side. The legacy source
uses the interior size and calls this configuration `size = 3`.

Treat the reported 2014 first-player win of **13–12** as a target for independent
reproduction. That would be an exact future margin of `+1` for Player 0 from the
empty 5×5 board. Establish it with a complete, independently verified result for
that root and a checked optimal action. The evidence in this snapshot reaches
complete 3×3 proofs and bounded 5×5 tests.

## Build and smoke checks

Use Rust/Cargo, Python 3 for the coordinator, and a durable local filesystem.
The workspace declares Rust 1.85. The handoff build used Rust 1.100.0 on macOS
arm64. Cargo uses the checked-in lockfile and fetches its crates on a cold build.
The Rust tests use the checked-in Java-derived move traces without a JDK.

```sh
cargo build --locked --release --workspace --bins
cargo test --locked --workspace --release -- --test-threads 1

./target/release/shark replay --json AB BA CB BC
./target/release/shark analyze --size 2 --tt-mb 2 --unlimited --nodes 1000000 --json
./target/release/shark analyze --size 3 --tt-mb 2 --unlimited --nodes 20000000 --json
./target/release/shark analyze --load examples/ladder.r818 --depth 1 --nodes 100 \
  --tt-mb 2 --no-capture-prefixes --no-component-endings --json
./target/release/shark tablebase plan --size 5 --max-remaining 60 --json
```

Replay ends at `[0,1]` with Player 1 still to move. The 2×2 and 3×3 searches
prove `+2` and `−3`, respectively, from the mover's perspective. The ladder
proves `+6` with `CD` in three visits. `exact: true` certifies a solved position.
An unresolved horizon or an interrupted search may return an estimate. The
last command computes raw counts and a storage plan without generating rows.
The 5×5 raw backend has `2^60` edge masks, about 1.153 exabytes of one-byte
scores before storage overhead. Production planning needs the reduced graph
backend and measurements of its native state space.

## Native solver and checkpoint workflow

`engine/` contains the rules, bounded search, exact capture and component
reductions, and strings-and-coins graph identities. `store/` contains the
sharded census, solve and verification phases and immutable proof packs.
`tools/graph_workers.py` uses the public CLI to prepare work in layer order,
run CPU workers on immutable lower-layer inputs, ingest their results, and
verify the recurrence. Score ingestion and verification are separate steps.

This small run deliberately stops after one unit of census work and then
resumes in the same work directory. It expects a nonzero status on the first
invocation. Inspect `checkpoints_retained` and the source phase before resuming.

```sh
mkdir -p .build
work2=$(mktemp -d .build/handoff-2.XXXXXX)
python3 tools/graph_workers.py --work-dir "$work2" --size 2 \
  --source-backend mutable-shards --source-partition-bits 1 --source-cache-mb 5 \
  --source-open-shards 4 --source-apply-shards 10000 --workers 2 \
  --max-seconds 120 --max-work 1
./target/release/shark tablebase status-mutable-shards "$work2/source.r818md" \
  --cache-mb 5 --open-shards 4 --json
python3 tools/graph_workers.py --work-dir "$work2" --source-cache-mb 5 \
  --source-open-shards 4 --source-apply-shards 10000 --workers 2 --max-seconds 120
./target/release/shark analyze --size 2 --mutable-shards "$work2/source.r818md" \
  --tb-cache-mb 5 --shard-open-parts 4 --depth 0 --nodes 1 --tt-mb 0 --json
```

The resumed run expands, solves and verifies 94 rooted positions. The probe
inside `analyze` proves `+2` in one visit. A repeat coordinator invocation after
completion applies zero worker rows.

For a bounded end-to-end 3×3 reproduction, use a fresh work directory and
retain it if any stage reaches its cap. The coordinator runs before the pack
export, and verification reopens the exported pack. If you set a custom Cargo
target directory, pass `--binary PATH` to the coordinator and use that same
binary for the CLI calls.

```sh
work3=$(mktemp -d .build/handoff-3.XXXXXX)
python3 tools/graph_workers.py --work-dir "$work3" --size 3 --source-backend mutable-shards \
  --source-partition-bits 2 --source-cache-mb 65 --source-open-shards 64 \
  --source-shard-mb 64 --source-control-mb 64 --source-apply-shards 100000 \
  --source-journal-mb 16 --workers 2 --cache-mb 1 --open-parts 1 \
  --max-seconds 300 --step-time-ms 180000 --max-states 100000 --max-work 100000 \
  --max-transitions 10000000 --worker-work 2000 --ingest-work 2000 --prepare-work 100000 \
  --batch-states 256 --task-states 1000 --shard-bits 4 --bundle-mb 1 \
  --index-scratch-mb 1 --max-result-data-mb 16 --max-artifact-mb 16 --sort-mb 1 --scratch-mb 1
./target/release/shark tablebase pack-mutable-shards "$work3/source.r818md" \
  --output "$work3/proof.r818gp" --cache-mb 65 --open-shards 64 --shard-mb 64 --control-mb 64 \
  --sort-mb 1 --scratch-mb 16 --max-states 100000 --max-work 100000 \
  --max-transitions 10000000 --time-ms 60000 --json
./target/release/shark tablebase verify-pack "$work3/proof.r818gp" \
  --cache-mb 1 --max-work 100000 --max-states 100000 --max-transitions 1000000 \
  --time-ms 30000 --json
```

Expected output is 53,559 rooted states, `bellman_verified: true`, and
`root_future_margin: -3`. The 365,981-byte reference pack has SHA-256
`9eae776bc87be391eb1c3fca26e71297641c25a00f72549ec3d37d508bc84af2`.
A separate earlier arbitrary-position coverage audit used 53,604 cores for
all 16,777,216 physical 3×3 edge masks. That is a different artifact.
During handoff validation an initial 60-second census step stopped at 51,899
discovered states. Reopening the same work directory with the higher step limit
completed verification and reproduced the reference SHA-256.

## Resume and scale

- On the Mac, `.build/completed-preparation-native3` is a completed native
  3×3 workspace with `source.r818md/`, a lower catalog and `proof.r818gp`.
  `.build/native-workers3-20261025` is another completed calibration at epoch 1.
  Its `source.r818md` is a symlink to `.build/mutable-shards3-20261025` in the
  Mac checkout. The completed reports each account for 53,559 verified rows.
  These named workspaces and their proof bytes are local to the Mac. No
  resumable full 5×5 checkpoint was identified in the checkout.
- For a retained run, reopen the same `--work-dir` with the same source
  layout, root mask, board size, normalization and routing. Keep
  `coordinator.json`, the entire source directory, the current epoch's layer
  packages and progress, worker results, and the catalogs plus referenced
  parts. Copy them from a quiescent writer state through a separate approved
  data transfer. Preserve relative catalog paths and resolve local symlink
  dependencies before migration. Check status and open the source with the
  same version before relying on a migrated checkpoint.
- Run one coordinator per work directory. Compare `phase`, `states`, `expanded`,
  `solved`, `verified`, and the per-run worker/applied counters across a resume.
  Bound work, time, worker count, aggregate cache, open files and scratch
  independently. A file cap applies to an individual file. Allow space for the
  live source, worker transport and results, sort staging and retained catalogs.
- This is a CPU and storage workload. Workers can run concurrently after the
  required lower layers are available. Census, ordered ingestion, and final
  verification still have serial stages. Routing is fixed when the source is
  created. Use stage counts, measured I/O, actual allocated disk bytes and peak
  staging to calibrate scaling. The 2×2/3×3 rates and the historical reported
  state count do not give a measured native full-board count or ETA. Larger
  bounded calibration, distributed coordination and general playing strength
  remain open. See [the measured scenarios](docs/solve-estimate.md) and the
  [solver status](docs/solver-status.md).

The public snapshot contains source and small deterministic fixtures. The
Mac-only workspace data, legacy Java distribution and raw measurement logs are
outside it. Fresh Java differential checks require the original reference
distribution. The Cloud host and an actual cross-host checkpoint transfer need
their own verification. [Native worker and recovery details](docs/native-workers.md)
