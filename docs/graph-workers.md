# Exact graph worker jobs

The coordinator now defaults to [packed tasks](packed-jobs.md), with bounded
input volumes and result databases that checkpoint within tasks. Use
`--job-layout files` to run the individual-file workflow documented below.
Existing prepared packages remain readable on resume. The original file-based
measurements describe earlier code; reproducing that layout now requires this
explicit flag.

Opt-in [artifact retirement](job-retirement.md) removes fully ingested worker
inputs/results while retaining the census, source receipts and final independent
verification. Add `--retire-jobs` to the runner for either layout.

The compact position store can export its next unsolved edge layer as portable
jobs. Independent worker processes compute scores using shared
[immutable lower shards](sharded-packs.md). The coordinator ingests results in
source order with transactional replay receipts, then independently verifies
the whole database before allowing exact search or full publication.

This extends the reduced-graph pipeline to multiple solver processes. Census,
ingestion and final verification still use one mutable database and one writer.
It is a local file workflow, without remote dispatch or distributed leases.
The runner uses [incremental publication](incremental-shards.md) for lower layers.
Explicit [recovery](worker-recovery.md) retains the census and a verified prefix
when a worker result fails verification. Mutable sharding, scalable coverage,
automatic fault handling, and stronger general play remain unfinished.

## Bounded local coordinator

Build the binary, then run the standard-library Python coordinator on 2×2:

```sh
cargo build --release
python3 tools/graph_workers.py --work-dir .build/workers2 --size 2 \
  --job-layout files \
  --workers 2 --cache-mb 1 --open-parts 1 --max-seconds 30 \
  --step-time-ms 5000 --task-states 3 --shard-bits 2 \
  --scratch-mb 1 --sort-mb 1 --max-artifact-mb 16
```

Rerun the same command to resume a checkpoint. A completed workspace returns its
verified source without launching jobs again. Resource limits may be changed
on resume; the board must match `coordinator.json`. Existing catalog partition
bits and block size must match or be rebuilt explicitly. A new workspace defaults to
2×2. The script does not silently remove work caps, start remote machines, or
launch a full 5×5 computation.

The runner uses an OS advisory lock to exclude another coordinator on the same
workspace. It keeps at most `--workers` job futures in flight (1–64), launches
solver subprocesses, and ingests their results in order. Workers share read-only
catalogs and never open the mutable database. Completed result files can be
reused after interruption; ingestion validates them. A progress marker is saved
after each successful ingestion. A crash between that commit and marker update
is safe because the database receipt is authoritative.

`--max-seconds` bounds the whole invocation; each graph command also has a
cooperative `--step-time-ms` limit and the stated state/work/cut caps. A command
failure stops the run with retained checkpoints. At the overall deadline the
runner terminates an outstanding command; database rows and receipts recover
from the last durable commit. A killed publisher can leave owned temporary
files or an unpublished generation. File syncs, operating-system recovery and
process termination can add latency around the deadline.

The work directory belongs to this coordinator. Editing its source through an
independent solver can make prepared jobs stale; mismatched source cursors are
rejected. Existing jobs and result payloads are immutable. A source that fails
final Bellman verification is not repaired automatically; restarting the runner
does not convert a false score into an exact value.
Use `restart-position-solving --from-verified` to begin a new fenced attempt,
then resume the runner. New jobs and progress go under `epoch-<16 hex digits>/`;
the earlier files remain available for diagnosis. An optional
`--reuse-snapshot CATALOG` supplies previously published closed inputs for
covered layers without copying them. See the [recovery commands and trust
contract](worker-recovery.md).

## Individual commands

The same protocol is available without the Python runner:

```sh
# Finish enumeration and stop before solving.
./target/release/shark tablebase build-position-store .build/jobs2.r818db \
  --size 2 --census-only --cache-mb 1
./target/release/shark tablebase prepare-position-jobs .build/jobs2.r818db \
  --output .build/layer0 --shard-bits 0 --task-states 1000

# The first layer is the empty graph: zero-width rank and no child inputs.
./target/release/shark tablebase solve-position-job \
  .build/layer0/0000/0000000000000000.r818job --output .build/terminal.r818result
./target/release/shark tablebase ingest-position-job .build/jobs2.r818db \
  --job .build/layer0/0000/0000000000000000.r818job \
  --result .build/terminal.r818result

# For each later nonempty layer E, publish a closed prefix through E-1,
# prepare jobs, compute them independently, then ingest in jobs.txt order.
./target/release/shark tablebase extend-position-shards .build/jobs2.r818db \
  --output .build/lower.r818gs --max-remaining 1
./target/release/shark tablebase prepare-position-jobs .build/jobs2.r818db \
  --output .build/layer2 --shard-bits 0 --task-states 1000
./target/release/shark tablebase solve-position-job \
  .build/layer2/0000/0000000000000000.r818job \
  --graph-shards .build/lower.r818gs --output .build/layer2.r818result
./target/release/shark tablebase ingest-position-job .build/jobs2.r818db \
  --job .build/layer2/0000/0000000000000000.r818job --result .build/layer2.r818result

# After every job in every layer has been ingested, perform verification.
./target/release/shark tablebase build-position-store .build/jobs2.r818db
```

The last command must be run after all layers, not just the two illustrated
above. The local coordinator supplies that loop and chooses the actual next
nonempty layer. `--census-only` also works on the full-key graph reference store;
it reports `phase_boundary` and does no solving or verification.

Each prepared directory contains `manifest.json`, an ordered `jobs.txt`, and
files at `<hash prefix in four hex digits>/<global ordinal in sixteen hex digits>.r818job`.
Jobs never cross an edge layer or selected hash prefix. A positive
`--task-states` cap splits larger partitions. Preparation checks normal forms
from one source snapshot and publishes the whole directory atomically. The
destination must not exist. It never changes source scores or its checkpoint.

## Proof and restart rules

Every action strictly decreases the number of remaining edges, including
capture normalization. A layer's jobs therefore have no dependencies on each
other. Their input catalog must match the source graph configuration and have
an actual maximum edge count below the job's layer. Exporting that catalog
rechecks every selected source score and dependency. Layer zero needs no input.
An explicit worker `--reuse-snapshot` permits a matching closed catalog with
higher layers too. All child queries are still strictly below the job layer;
the old parent score is never read. The coordinator's option takes the catalog
path and supplies this worker flag for covered layers.

A worker checks the source's physical/normalized identity, task scope, length,
header and payload checksums. It reconstructs each physical rank, checks full
canonical identity, hash routing, strict source order and normal form, and
evaluates every legal cut. Canonical child lookups use the input catalog's
bounded raw score cache, avoiding a redundant child-of-child probe. The result
is read back and checksummed before atomic replacement. A failed worker keeps
the old destination. Workers can finish in any order or compute the same job
twice; their successful result bytes are deterministic for that job.

Ingestion preflights both files and their complete job binding before mutation.
For each new row it checks the exact next source representative and score
range/parity. The row, solved count, source cursor, accepted cut count, and
job receipt are committed together with immediate durability. A retry seeks
directly to the saved rank/score ordinal instead of re-labeling the committed
prefix. Whole-file checksum preflight still reads both files. Prefix CRCs
stored in the receipt are checked against final file CRCs at job completion.
Out-of-order or stale jobs cannot skip rows; conflicting results cannot replace
an existing receipt. Previously committed batches survive a later failure.

Ingestion does **not** recompute each score's Bellman maximum on the coordinator.
That would put the full solve cost back on one process. It advances only the
solve phase. Search refuses incomplete sources, and full publication requires
completed verification. The final independent ascending verification scans every
row and dependency; a false score with repaired checksums is rejected before
`Phase::Complete`. Publishing a solved prefix also rechecks all of its scores.
CRCs protect integrity and context, not authenticity against an attacker.

Receipts live in the same redb database at `r818_position_jobs_v1`. Their 28-byte
key includes the 16-byte package generation, layer, partition bits/prefix and
job ordinal. The 544-byte value retains both complete 256-byte headers, row
position, accepted transitions, and rolling input/output CRCs. Full headers are
compared, so a short checksum is not the receipt's identity. Receipts are retained
for idempotent replay and are additional to graph-index storage.
After an explicit recovery restart, receipt keys add an eight-byte solve epoch;
ingestion rejects earlier epochs before consulting their receipts.

## Resources and encoding

All operations retain bounded buffers. Job preparation streams the source
without sorting or an all-job list in memory; the text index is streamed too.
Workers hold one input/output buffer, a configured shard cache and bounded graph
labeling state. Ingestion uses two stream buffers and at most 4,096 rows per
transaction. File bytes, task count, graph count, work, cuts, cancellation and
time have separate caps. The coordinator's subprocess count is bounded; each
subprocess owns its own cache and runtime overhead.

`R818WJ01` jobs and `R818WR01` results use a 256-byte version-one header. It
contains the complete 152-byte `R818PX01` source identity, package generation,
edge/hash-prefix scope, row count, ordinal, payload checksum, job-header/payload
binding for results, header checksum and transition count. Scalar fields are
little endian except the graph words inside the source identity.
Recovery attempts use the same header size with `R818PX02` source identity and
`R818WJ02` / `R818WR02` jobs/results. Their epoch is stored in the final eight
header bytes and bound into checksums. Epoch-zero encodings remain unchanged.

A job payload stores only fixed-width **big-endian colex ranks** of physical
remaining-edge masks. Width is `ceil(log2(choose(board_edges,E))/8)`, using zero
bytes when the layer has only one possible mask, and at most eight bytes on
5×5. The hash and full graph are reconstructed from the mask. Results carry one
signed score byte per row in exactly that order, without repeated keys/actions.

For `N` selected records and `J` jobs, payload/header bytes are at most
`8*N + 256*J` for job inputs and exactly `N + 256*J` for results. The job index,
manifests, progress markers, receipts, source database, lower catalogs, retained
generations and filesystem allocation/metadata are additional. Completed jobs
are kept by default; `--retire-jobs` removes consumed input/result payloads and
keeps small recovery markers. Catalog generations remain; v2 catalogs share
referenced generations. Unused immutable generations have no collector.

At the conditional historical Shark count, `9*N` job/result payload bytes alone
would total 739,697,235,786,306 bytes, about 740 TB, before that additional storage.
With retirement this is cumulative production rather than retained payload
storage; peak working storage must include the remaining artifacts above.
This is a codec upper scenario, not a measured native full-board count. Raising
worker count does not remove census, publication, ingestion or verification
bottlenecks. Incremental catalogs now avoid rebuilding lower data. Mutable
sharding, packed task/result storage and lifecycle management remain necessary
for a practical large pipeline. No native months-long ETA follows from this implementation.

The default task size is also a small-job setting. At that historical count,
100,000 rows per job would require **at least 821,885,818 jobs and 1,643,771,636
job/result files**. Current default state/task/artifact caps prevent that launch;
merely raising them would leave an impractical file layout. For task cap `K`
and `P` nonempty edge/hash partitions,
`max(P,ceil(N/K)) <= J <= ceil(N/K)+P-1`. Larger jobs, packed task descriptors,
aggregated results, checkpointed worker execution and safe data retirement need
representative measurements and further implementation. Current files and
receipts establish the protocol, not a production historical-scale layout.

## Validation

The initial whole-prefix coordinator completed 2×2 in 4.249 seconds with two solver
processes, 46 jobs, 94 normalized rows and 506 cuts. Its 11,935 input-file bytes
and 11,870 result bytes include per-job headers; 12 nonempty layers were used.

With that publisher on 3×3, an invocation hit its 60-second deadline after 53,522 rows and 710,216
worker cuts. The source reopened in the solve phase with that exact progress.
A second invocation completed the remaining 37 rows / 686 cuts and independent
verification in 24.526 seconds. All 53,559 rows were verified, proving opening
margin −3. The resulting 365,981-byte pack is byte-identical to the earlier
verified reference, including every stored key and value.

There are 293 jobs, totaling 233,039 input bytes and 128,567 result bytes.
The final closed database retains 4,337,664 bytes, including its receipt table
and spare capacity. Its file size is not a per-record codec measurement.
The two invocations total about 84.53 seconds excluding the gap between them;
the earlier serial census/solve/verify took 14.795 seconds without the added
publication stages. Worker execution, setup, repeated prefix publication and
durable ingestion are additional stages here. This demonstrates restart and
semantic correctness, not a measured speedup. The
[incremental publisher](incremental-shards.md) subsequently completed the same
workflow in 35.466 seconds and wrote each current part once. Small 3×3 data fit in system cache.

Commands, resource observations, byte comparisons and footprint arithmetic are
retained in the local measurement record.
No full 5×5 solve or enumeration was launched.

The complete worker path is checked against independent minimax for every
physical 2×2 position and returned move, with plain graphs and capture prefixes,
including zero-bit hash collisions. Tests cover process workers while the
mutable database is locked, partial receipt/reopen/replay, out-of-order jobs,
quotas/cancellation, wrong input configuration/layer, malformed physical ranks,
corrupt headers/payloads, false scores with repaired checksums, and a forced
5×5 capture tail whose normalized job has one terminal row. The local runner is
also tested through an interrupted census, resumed solve and idempotent rerun.
