# Workers with the native sharded source

`ShardedPositionStore` can prepare resumable packed inputs and ingest results
from the existing independent workers. Workers continue to read immutable
lower-layer catalogs; they do not open the mutable source. No single-file
index copy or per-task input files are needed.

## Bounded local use

This example solves only the small 2×2 game:

```sh
python3 tools/graph_workers.py --work-dir .build/native-workers2 \
  --source-backend mutable-shards --size 2 --source-partition-bits 1 \
  --source-cache-mb 5 --source-open-shards 4 --source-apply-shards 10000 \
  --workers 2 --max-seconds 120
```

The runner saves `source_backend` and native routing in `coordinator.json`.
Native data lives in `source.r818md/`; the legacy backend retains its existing
`source.r818db` file. Later invocations can omit the backend/routing selectors.
Explicit mismatches are rejected. Caches, individual file caps and work limits
can change on resume; routing remains fixed. Legacy mode stays the default for
new workspaces. Native mode requires packed jobs. Add `--retire-jobs` to remove
fully consumed inputs/results through the [shared retirement protocol](job-retirement.md#native-sharded-source).
The default retains them.

Source caches/handles/file caps have separate `--source-*` flags. Worker input
caches still use `--cache-mb` and `--open-parts`. Source redo targets and logical
journal bytes use `--source-apply-shards` and `--source-journal-mb`. Work, time,
state, action, batch, task, volume, scratch and artifact limits retain their
existing meanings. A bounded stop retains native redo, preparation checkpoints,
worker checkpoints and replay receipts. Repeat the same command to continue.

The low-level source commands are:

```text
shark tablebase prepare-mutable-stream SOURCE_DIRECTORY --output INPUT_DIRECTORY
shark tablebase ingest-mutable-bundle SOURCE_DIRECTORY --job VOLUME --result RESULTS
shark tablebase ingest-mutable-job SOURCE_DIRECTORY --job JOB --result RESULT
shark tablebase retire-mutable-bundle SOURCE_DIRECTORY --job VOLUME --result RESULTS
shark tablebase retire-mutable-job SOURCE_DIRECTORY --job JOB --result RESULT
```

They accept `--cache-mb`, `--open-shards`, `--shard-mb` and `--control-mb` for
the native source. Ingestion additionally accepts `--apply-shards` and
`--journal-mb`. Workers use the unchanged `solve-position-bundle` command.
Publish lower inputs with `extend-mutable-shards --max-remaining E-1`; a
layer-zero worker needs no catalog. After all rows are ingested, bounded native
build commands run the independent verifier before exact source reads are enabled.

## Shared preparation

The preparation engine operates over source-row and cursor-validation
callbacks. The original index supplies a redb snapshot; the sharded index holds
its operation gate and supplies bounded shard reads. The same preparation
journal, packed-volume format, task cuts, index-copy checkpoint and crash
recovery code serve both backends.

Only synced sealed volumes enter `volumes.txt` and the manifest prefix.
Consumers can ingest that prefix between preparation calls while later volumes
are still being built. Source identity, census count, epoch, anchor cursor and
published prefix constrain subsequent preparation. A source cannot advance
beyond unsealed input rows. Raising quotas does not split previously defined
tasks or change their CRCs. The preparation journal has an additional database
cache equal to one native source cache allocation; it is separate from source
caches and its retained file capacity is additional to artifact payloads.

## Atomic result ingestion

Accepted task rows must match the next physical source representatives exactly.
Scores must fit their reconstructed graph's coin count and parity. Task/result
headers, payload CRCs and exact attempted-action totals are bound to durable
receipts. Packed task CRCs resume from committed receipt prefixes rather than
rereading all earlier scores. A volume cursor skips completed tasks on retry.

Score writes still use the native cross-file redo journal. Worker batches use
`R818MJ02`, whose 258-byte checkpoint links a 1,156-byte `R818MR01` receipt step.
The step binds the immutable source layout/generation, redo sequence, before
and after source progress, exact task/result headers and before/after receipt
images. Its bytes count against the logical journal quota. Ordinary native
census/solve batches retain the compatible 250-byte `R818MJ01` form.

The receipt step and redo checkpoint commit in one control transaction before
shard writes. Each shard commits an idempotent target revision. Only after every
target is acknowledged does a control transaction publish the shard catalog,
source cursor/counters, receipt and any transition into verification together.
Missing, damaged or mismatched receipt links prevent checkpoint publication.
Recovery can finish an already prepared batch without opening worker files.
The volume cursor advances after the task receipt is complete; a crash in that
gap replays the receipt and advances the cursor without writing scores twice.

`--apply-shards 0` deliberately leaves a prepared batch. Source progress and
receipt position stay unchanged until redo finishes. A native build call with
zero graph work can drain redo, after which ingestion resumes its task/volume
receipt. Reports distinguish attempted graph work, committed source rows,
applied shard targets and pending redo. The runner recognizes both prepared
work and applied redo as progress while enforcing its invocation deadline.

## Epochs and verification

Score recovery reuses the census and increments the existing native solve epoch.
Old task/result headers are rejected even if they have completed receipts.
`--from-verified` preserves the committed successful verifier prefix. Parent
scores are recomputed by workers; an explicitly selected earlier immutable
snapshot may supply only strictly lower child scores.

Transport checks do not certify game values. A checksum-valid false worker
score can pass ingestion, but independent recurrence verification must reject
it before the source becomes exact. Closed-prefix publication also rechecks
its selected recurrence. Native test coverage includes false-score repair from
a retained verified prefix, both small-board normalization policies, forced
hash collisions, pending-receipt recovery and only a four-edge 5×5 tail.

## Bounded 3×3 recovery check

The existing 53,559-row rooted 3×3 census was retained and its solve epoch
advanced from zero to one. Packed preparation, independent workers, native
ingestion and final verification recomputed every score in 45.463 seconds of
command wall time. The workers evaluated 710,902 actions; the source verifier
checked them independently and returned opening margin −3. A repeated
coordinator invocation performed zero worker/ingestion rows. Export and reopened
pack verification reproduced the byte-identical 365,981-byte reference proof.

This was recovery against an explicitly supplied earlier verified immutable
snapshot, supplying only lower-layer children. It did not rebuild the census or
measure fresh catalog publication. Two workers were configured, but each layer
fit one volume, so this check does not demonstrate parallel speedup. Worker and
ingestion calls were capped at 2,000 rows; the run made 44 calls to each.
The source used a 65 MiB aggregate database cache and at most 64 cached shard
handles. `wait4` reported peak RSS of 49,184,768 bytes; this observation does
not measure the sum of concurrently resident processes.

Retained transport, preparation/result databases, manifests and the output proof
totaled 210,034,613 logical bytes in 148 files, with 86,069,248 allocated bytes.
Preparation/result database capacity dominates that small run. The reused native
source separately retained 283,066,368 bytes after recomputation. These totals
precede native transport cleanup. Preparation-journal and receipt capacity still
need accounting in a production disk budget.
The local measurement record retains
commands, limits, resource observations, source hashes and validation scope.

That integration milestone passed all 201 workspace release tests and 38 focused debug checks
covering shared preparation, legacy worker recovery, native redo and the new
native worker/CLI path. A CLI debug test initially hit its five-second census
step deadline; its debug-only deadline was raised to twenty seconds, preserving
the release deadline, row quotas and recovery assertions. The record retains
that attempt and the final checks. The original 22 Java reference files remain
unchanged.

The later [native cleanup check](job-retirement.md#native-completed-workspace-cleanup-2026-10-25)
removed the 48 consumed input/result files without recomputing scores, including
resumption after only one result was removed. Logical workspace files fell from
210,034,613 to 108,092,453 bytes; 107,692,032 bytes of preparation-journal capacity
remain. Source progress and the byte-identical reference proof are preserved.
The local cleanup record keeps this
separate from the earlier recovery/solve timing.

Native transport retirement now uses authoritative native receipts with the
shared durable marker/unlink implementation. Receipt aggregation/retirement, source-data and
unused-generation collection, distributed leases and automatic failure repair
remain unfinished. Rooted-DAG completion does not establish arbitrary-position
coverage or strong general play. A native full-board count and representative
large-data rates remain unknown. No full 5×5 solve or census is requested by
these examples, and this feature does not establish a months-long ETA.

Completed native preparation now keeps all source/layout/epoch/cursor metadata
in a [1,040-byte checkpoint](completed-preparation.md). Migrating the existing
24-journal workspace reduces its retained preparation files from 107,692,032
to 24,960 logical bytes, without changing any source or proof bytes. A fresh
3×3 workflow through census, workers, verification and retirement produces the
same reference proof and the same compact checkpoint total. Active journals,
source receipts/data and unused immutable generations remain separate concerns.
