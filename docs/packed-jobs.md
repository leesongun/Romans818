# Packed tasks and checkpointed workers

The local coordinator now defaults to packed input volumes and transactional
result containers. It prepares, computes and ingests these directly; it does
not first create one file per task. `--job-layout files` retains the original
[individual-file protocol](graph-workers.md), and existing prepared packages
are recognized from their manifests when resuming.

The coordinator now uses [resumable preparation](preparation.md) for new packed
packages. `prepare-position-stream` checkpoints input ranks and index copies
and publishes sealed volumes incrementally. `prepare-position-bundles`, described
below, remains the atomic preparation command and reference path.

Logical tasks still partition one edge layer by hash prefix and a row cap.
Several tasks share each bounded input volume, and one result database belongs
to that volume. Workers retain their lower-catalog cache while processing tasks
in one command. Their durable checkpoints also work **within** a task, so a
larger task need not finish inside one time/work allowance.

## Bounded use

```sh
cargo build --release
python3 tools/graph_workers.py --work-dir .build/packed2 --size 2 \
  --workers 2 --cache-mb 1 --open-parts 1 --max-seconds 30 \
  --step-time-ms 5000 --task-states 1000 --shard-bits 2 \
  --bundle-mb 1 --index-scratch-mb 1 --max-result-data-mb 1 \
  --sort-mb 1 --scratch-mb 1 --max-artifact-mb 16
```

The runner keeps at most `--workers` volumes in flight. It launches a worker
command for each volume, resumes it after a work/time quota when new rows were
committed, and ingests completed volumes in source order. A task/volume cursor
and the existing source receipts make ingestion resumable. Completed input,
result and progress files remain in place. A completed source rerun launches no
workers. Epoch recovery uses the same separate directories and stale-job fences
as [individual tasks](worker-recovery.md).

`--worker-work` and `--ingest-work` optionally set smaller packed step budgets;
otherwise they inherit `--max-work`. Resumable preparation has a separate
`--prepare-work` option and an index-copy allowance; publication, census and
final verification keep the main work budget. Atomic preparation/publication
still require their selected data to finish in that operation. A zero-progress
step or an error stops the run instead of spinning.
The overall deadline terminates outstanding subprocesses; result/source files
recover their last committed transactions on resume.

Individual native commands are available too:

```sh
./target/release/shark tablebase build-position-store .build/source2.r818db \
  --size 2 --census-only --cache-mb 1
./target/release/shark tablebase prepare-position-bundles .build/source2.r818db \
  --output .build/packed-layer0 --bundle-mb 1 --shard-bits 0
./target/release/shark tablebase solve-position-bundle \
  .build/packed-layer0/0000000000000000.r818jobs \
  --output .build/packed-layer0.r818resultdb --cache-mb 1
./target/release/shark tablebase ingest-position-bundle .build/source2.r818db \
  --job .build/packed-layer0/0000000000000000.r818jobs \
  --result .build/packed-layer0.r818resultdb --cache-mb 1
```

For later layers, publish closed lower shards and pass `--graph-shards CATALOG`
to the worker. `--reuse-snapshot` has the same strict-descending-child contract
as individual workers. Rerun a stopped native worker or ingestion command with
the same paths; a nonzero quota-stop exit includes JSON with
`checkpoint_retained:true`. Final `build-position-store` verification remains
necessary after all layers.

One process owns a result database at a time. The coordinator waits for a
volume's worker to finish before opening its results for ingestion; workers on
other volumes can continue. Two worker processes must use different result
paths. Result files use the project's redb backend and compatible binaries;
they are not a newly specified database-independent transport format.

## Preparation and immutable inputs

`prepare-position-bundles` streams the next unsolved source layer in
edge/hash/rank order. It reconstructs and checks every selected identity and
normal form. Prefix changes, the task-state cap and volume boundaries finish a
task. A task never crosses a volume. Reaching the temporary-index cap also
closes the current volume. No list of all tasks is held in memory.

Each prepared directory contains `manifest.json`, `volumes.txt`, and files
`<16 hex digits>.r818jobs` in ingestion order. Tasks retain the existing
`R818WJ01` / `R818WJ02` header and rank encoding. Their ordinal is global within
the layer package, so source receipt keys keep their existing meaning.

A volume starts with a 256-byte `R818WB01` header. It binds the complete source
identity, generation, layer, hash width, epoch, first task ordinal, task/row
counts, index offset, file length and index checksum. Task frames follow, each
with its complete 256-byte task header and rank payload. A trailing fixed
32-byte index gives each frame's offset, length, header checksum and a checksum
bound to its volume scope and local slot. Opening validates header bounds;
worker/ingestion commands scan the compact index checksum, and each selected
frame checks exact scope and ordinal before use. Payload CRCs are accumulated
as rows are processed and must match before task completion.

The exporter writes the current index to one bounded temporary file, then
appends it to the volume and removes the temporary. Its scratch cap is separate
from completed artifact bytes. Input volumes, index entries, manifest and text
listing consume the package artifact cap. A volume's file cap includes its
header, frames and index. All files are synced before the prepared directory
is atomically renamed. Failed preparation removes only its owned staging and
leaves the source unchanged. This atomic preparation command is not resumable;
use `prepare-position-stream` for checkpointed input generation and sealed-prefix
publication. A killed atomic exporter may leave its unpublished staging directory.

## Worker transactions and ingestion

A result database binds the complete input-volume header in metadata. Its
`R818RJ01` identity and `R818RP01` progress record track completed tasks, rows
and cuts. Each task retains its full input header, row position, cuts, rolling
input/output CRCs and previous source cursor in a 344-byte value. Scores use
chunks of at most 4,096 bytes keyed by task ordinal and chunk index.

For each batch the worker reconstructs rows, enforces source order and normal
form, evaluates every cut using only lower children, and checks score range and
parity. Score chunks, task checkpoint and volume progress commit in one
immediately durable transaction. A quota interruption can discard only the
unfinished parent; complete rows in that transaction are retained. A process
crash discards an uncommitted transaction. Resume seeks directly to the next
rank, validates the saved previous cursor, and continues the CRCs. It does not
scan or relabel the committed prefix. The final input CRC must match before
the task is marked complete. A malformed input can therefore leave a partial
checkpoint, which is never treated as a completed task.

Ingestion exposes a completed task as the same logical header/score stream as
an individual result file, retaining full job binding and the existing
transactional source receipts. It checks each row against the exact next source
representative. Input/output CRCs advance with the source receipt and must
match at task completion. Unlike individual-file ingestion, this path does not
preflight the entire task payload on every restart. It trusts the committed
prefix and checks newly consumed bytes incrementally; inputs and results must
remain immutable during ingestion. A checksum failure can retain earlier source
batches, and the source remains incomplete until independently verified.

A separately bound volume cursor skips already completed task receipts on
restart. A crash after a task receipt commits but before that cursor advances
replays the task receipt with zero new rows, then advances safely. The compact
index is rechecked on open; already consumed payloads are not rescanned on a
no-op replay. Changing a volume's bound header or epoch is rejected. This is an
immutable-input/checkpoint contract, not authentication against an attacker.

Ingestion still does not independently compute each worker score. The ascending
source verifier and publication checks remain the proof boundary. Tests with
false legal scores and repaired result CRCs fail that verifier; the source can
then recover through a new [solve epoch](worker-recovery.md).

## Storage and resource bounds

For `N` rows, `J` logical tasks and `V` volumes, input files use at most
`8*N + 288*J + 256*V` bytes, excluding listing/manifest bytes. This includes the
32-byte index entry per task; zero-width terminal ranks still work.

Let `C = sum(ceil(task_rows/4096))`. Complete result key/value bytes are
`N + 352*J + 16*C + 314*V`, before table metadata, database pages and spare
file capacity. A worker checks the conservative per-volume bound
`N + 352*J + 16*(ceil(N/4096)+J-1) + 314` against
`--max-result-data-mb` before opening its output. The result-data budget is
**not** a physical file-size cap. Small result databases can retain much more
file capacity than their score payload.

Source receipts still cost 572 bytes per task at epoch zero, or 580 after a
recovery restart, before tree overhead. The volume cursor adds a 32-byte key
and 264-byte value per volume. Source indexes, lower catalogs, retained
generations, result history and filesystem metadata are additional.

There are `2*V` input/result files instead of `2*J`, plus the package/listing and
layer progress files. This allows coarser tasks without one file or one process
per task. It does not make the default tiny-job settings a proven full-board
layout. Input preparation is still organized per layer, with the resumable path
exposing sealed prefixes. Mutable census, preparation, source ingestion and final
verification still have one writer. Opt-in [transport retirement](job-retirement.md)
now removes fully ingested inputs/results, retaining recovery markers and source
receipts. Source-data and unused-generation retirement, remote dispatch and
representative cold-data measurements remain open.

Memory is bounded by the configured caches, stream buffers, one score chunk and
one batch of at most 4,096 scores. A packed worker has **both** a lower-shard
cache and a result-database cache, each configured by `--cache-mb`. Ingestion has
source and result caches. Caches and runtime overhead add across processes;
`--open-parts` independently bounds lower-part handles.

## Validation and calibration

Tests cover within-task quota stops, worker/source reopen, complete replay,
multiple volumes, zero-bit hash collisions, epoch recovery, malformed headers
and indexes, budgets and false scores with repaired checksums. Every physical
2×2 value and returned action is compared with independent minimax. A real child
process exits without destructors after an uncommitted result write; the prior
checkpoint survives and computation resumes. A coordinator integration test
forces repeated two-row worker and ingestion steps and checks that the package
uses volumes rather than per-task files.

Bounded 3×3 measurements, full reference-pack comparisons and conditional file
count arithmetic are retained in the
local measurement record. No full 5×5 solve
or enumeration is needed for this calibration.

The rooted 3×3 run completed census, packed workers, ingestion and independent
verification in 37.403 seconds of command wall time. Its 293 logical tasks use
24 input volumes and 24 result databases: 48 data files, versus 586 individual
task/result files. Input volume bytes total 248,559. The separately validated
365,981-byte pack is byte-identical to the earlier reference, proving opening
margin −3.

This is **not a measured speedup** over the earlier 35.466-second individual-file
workflow. The runs differ in step budgets, and each small layer fits one volume,
so only one solver worker is active despite the configured maximum of two.
The new result containers also retain much more space on this tiny sample:
168,919 logical key/value bytes occupy 103,927,808 bytes of file capacity and
43,843,584 filesystem-allocated bytes. Pages and spare capacity must be measured
separately; this ratio must not be extrapolated as a full-board storage rate.

A separate copied source retains 7,292 verified lower rows and exports its
6,157-row layer 13 as one task. The worker stops after 4,090 rows and resumes
the remaining 2,067; ingestion does the same. With 997-row transactions, both
cross the 4,096-score chunk boundary. Worker command times are 0.254 and 0.131
seconds; ingestion times are 0.089 and 0.077 seconds. Replay applies zero rows.
Bounded native continuation then completes and verifies the remaining source,
including an actual transition-budget stop and successful resume. Its final
pack also matches the reference byte for byte.
