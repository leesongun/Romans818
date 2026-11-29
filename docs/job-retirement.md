# Retiring consumed worker artifacts

The local coordinator can now remove fully ingested worker inputs/results as
the solve proceeds. Enable this explicitly with `--retire-jobs`:

```sh
cargo build --release
python3 tools/graph_workers.py --work-dir .build/retired2 --size 2 \
  --workers 2 --cache-mb 1 --open-parts 1 --retire-jobs
```

The default still retains transport files. The option works with the default
streamed packed workflow on both source backends, and `--job-layout files` on
the single-file backend. It can also sweep already
consumed packages when resuming a completed workspace in its current solve
epoch. Retrying a finished sweep removes no further files or source rows.

This addresses working storage for transport artifacts. The census, mutable
source scores and receipts, preparation journals, manifests/listings, immutable
catalogs and all their parts remain available. Source-data retirement and
collection of unused immutable generations remain unfinished.

Completed preparation metadata is now retained in a
[1,040-byte checkpoint](completed-preparation.md) instead of a redb file. This
separate automatic finalization does not delete worker inputs or authorize
transport retirement. The dated measurements below retain their original
journal-capacity observations.

## Eligibility and proof status

The source database authorizes retirement:

- An individual job requires its complete durable ingestion receipt, including
  the exact job and result headers and completed checksums/counters.
- A packed volume requires its complete durable ingestion cursor, bound to
  the entire input-volume header. That cursor advances only after each task's
  source rows and complete receipt have committed. On first retirement, the
  result container must also match the volume and report all tasks complete.
- Configuration and solve epoch must match the current source. A marker from
  an unrelated database cannot authorize deletion. Old-epoch cleanup is refused.

**Consumed does not mean proved.** Retirement does not recompute scores, advance
verification or make an incomplete source available for exact lookup. Final
independent Bellman verification still reads every source row and dependency.
False worker values with repaired transport checksums still fail that verifier
after their transport files have been retired. Recovery retains the census and
generates new jobs in a fenced solve epoch; it does not need the old payloads.

Keep the artifacts quiescent while retiring them. The local coordinator waits
for the corresponding worker future and holds its workspace lock. Separate
workers or scripts must not reopen, rewrite or replace those files concurrently.
There are no distributed worker leases or reader pins for this operation.

## Durable deletion and restart

Before removing either payload, the native command publishes and syncs a
`<input name>.retired` marker in the input's directory. It contains the complete
header binding, canonical absolute input/result paths and file fingerprints.
The result is removed first, then the input; each unlink is followed by a
parent-directory sync on Unix. A retry also syncs the parents of missing files.

Every retry rechecks the source receipt/cursor and current epoch. The marker is
a recovery record, not authority or a score certificate. Both surviving files
are checked before either is removed. Symbolic links, wrong paths/layouts,
corrupt markers and files changed or replaced since marker preparation cause
an error that preserves the survivors. Even a byte-identical recreated file
is rejected when its fingerprint differs. Unix fingerprints include device
and inode; all platforms include length and modification time. These checks
assume exclusive ownership, rather than protection against a concurrent attacker.

The coordinator syncs its ingestion progress **before** retiring files and
advances a separate `retired_index` only after successful removal. If it stops
between those writes, the native marker resumes the remaining unlink. Listing
prefixes remain in order; the coordinator seeks directly to its retirement
cursor. Streaming preparation does not need previously sealed input files to
continue creating later volumes.

Cleanup markers bind local absolute paths. Keep the workspace at the same
location until pending retirement finishes. Markers, manifests, source receipts
and preparation journals are deliberately retained. A killed command can also
leave an unpublished owned staging directory, as with pack publication.

## Direct commands and resource limits

For an already ingested volume, inspect the operation before removing files:

```sh
./target/release/shark tablebase retire-position-bundle .build/workers2/source.r818db \
  --job .build/workers2/layer-00/0000000000000000.r818jobs \
  --result .build/workers2/results-layer-00/0000000000000000.r818resultdb \
  --cache-mb 1 --dry-run --json
```

Remove `--dry-run` to retire it. `retire-position-job` accepts the same flags
for an individual `.r818job` / `.r818result` pair. `--max-files 0` durably
prepares the marker without unlinking; `--max-files 1` removes at most one
payload and returns a resumable `io_budget` stop. The default is two. Time and
cancellation checks apply before preparing a marker and between unlinks;
filesystem/database recovery and sync latency are additional.

Dry runs create no retirement marker and remove no files. Opening an unclean
source or result database may still perform ordinary database recovery.
The operation holds a bounded marker buffer and configured database caches;
it does not reread every consumed rank or score chunk. A marker has a 640-byte
fixed prefix plus the two UTF-8 paths, each capped at 16,384 bytes. It records
headers, file lengths/modification times, Unix file identity and a CRC64.

Reports separate removed and remaining file counts and **logical file lengths**.
They do not promise equivalent free-space gains: hard links, open descriptors,
filesystem snapshots, allocation units and database capacity are separate.
The coordinator reports `retired_files_this_run` and
`retired_logical_bytes_this_run`. A crash after unlink but before report
publication can make invocation totals undercount; the filesystem and durable
markers remain authoritative.

Retirement removes consumed payloads from the working set. Peak storage still
depends on the unconsumed sealed prefix, active preparation volume/index,
worker window, result-database page/spare capacity, source index and retained
immutable generations. Individual-file and nonstreaming preparation can emit
a whole layer before consumption. Preparation's `--max-artifact-mb` remains a
cap on cumulative emitted bytes, even when earlier payloads have been removed.
Retirement does not reset that cap, graph counts or task limits.

## Native sharded source

The same marker codec and deletion engine serve `PositionStore` and
`ShardedPositionStore`. The adapter checks the native source's current solve
epoch and its complete task receipt or packed-volume cursor while holding the
native operation gate. A prepared redo batch has not published its receipt or
volume progress and cannot authorize deletion of its inputs. Earlier fully
committed volumes remain eligible. Every retry consults source receipts even
when a marker exists and both payloads are already absent.

Native retirement rejects all input/result/marker paths inside the canonical
source directory, including paths through a symlinked parent. Leaf symlinks are
also rejected. Source shards/control, scores, receipts and verification progress
are preserved. The shared `R818RT01` marker format and packed task/result formats
are unchanged. First-time packed result inspection uses a separate database
cache equal to one native source per-database allocation; it is additional to
the configured aggregate source cache.

To enable cleanup in a bounded native 2×2 run:

```sh
python3 tools/graph_workers.py --work-dir .build/native-retired2 \
  --source-backend mutable-shards --source-partition-bits 1 --size 2 \
  --source-cache-mb 5 --source-open-shards 4 --source-apply-shards 10000 \
  --workers 2 --max-seconds 120 --retire-jobs
```

`retire-mutable-bundle SOURCE_DIRECTORY --job VOLUME --result RESULTS` and
`retire-mutable-job SOURCE_DIRECTORY --job JOB --result RESULT` provide the
same `--dry-run`, `--max-files 0..2`, time and JSON options as their single-file
counterparts. Their reports use `mutable-job-retirement-v1`. They also accept
native cache, shard-handle and data/control-file caps. No graph work or redo
application is performed by cleanup. Resume pending score writes through a
bounded native build/ingestion call first when retiring their own transport.

The coordinator saves ingestion progress before cleanup, advances `retired_index`
only after the pair is removed, and can enable cleanup on an already completed
native workspace. The source remains responsible for independent verification
after cleanup. Native mode continues to require packed preparation; the direct
task command also supports portable jobs extracted from those volumes.

## Validation

Independent full-score minimax checks every 2×2 mask and optimal physical
action after complete individual-file and packed pipelines retire consumed
transport. Tests cover both normalization policies and forced hash collisions.
Streaming preparation continues after earlier sealed volumes are retired,
including reopen/recovery in a new epoch. Direct CLI tests exit between marker
publication and each unlink, then resume from separate processes.

Other checks retain both files on partial ingestion, reject unrelated-source
markers, stale epochs, corrupt markers, symlinks, changed survivors and wrong
paths, and verify dry runs, zero-unlink checkpoints and cancellation. Retirement
leaves source phase, row counts, scores, verification count and cut counters
unchanged. False-score tests still require independent recovery after payloads
are removed. The local coordinator is exercised with both job layouts,
completed-workspace sweeps and zero-work repeat invocations.
That retirement milestone passed 178 workspace tests in debug and release, using two test threads and
serial execution respectively after disk-space failures in earlier attempts.
Clippy with warnings denied, formatting and Python syntax checks pass. The
original Java reference digest is unchanged.

## Bounded 3×3 storage comparison

Fresh sequential runs use the same release binary, 1 MiB database caches,
streamed packed preparation, 1 MiB volume/index caps and a two-worker ceiling.
Each completes and independently verifies all **53,559 rooted rows**, margin
−3, across 293 logical tasks in 24 volumes. Each layer fits one volume, so the
worker ceiling does not demonstrate parallel scaling. This rooted DAG is not
the separate complete arbitrary-position coverage census.

| Observation | Retain payloads | Retire consumed payloads |
| --- | ---: | ---: |
| Coordinator seconds | 53.420 | 54.608 |
| Sampled peak sealed-input/result file lengths | 104,176,367 | 6,910,884 |
| Retained input/result files | 48 | 0 |
| Retained input/result file lengths | 104,176,367 | 0 |
| Retained recovery markers | 0 | 24 / 20,880 bytes |
| Whole-workspace logical bytes after close | 215,730,695 | 111,575,836 |
| Whole-workspace allocated bytes after close | 90,603,520 | 46,551,040 |

The sampler inspects sealed input volumes and result files every 50 ms; its
peaks are observations, not strict maxima. They exclude active preparation
files, journals, source/index storage and immutable dependencies. Whole-workspace
figures include those retained files. Result database file capacity contributes
103,927,808 baseline bytes, much more than the score payload. Source database
capacity is 4,337,664 bytes in both runs.

Retirement removes exactly 104,176,367 logical bytes in 48 files. Its repeat
removes zero files and computes zero worker rows. Both final published packs
contain 365,981 bytes and match the earlier verified reference byte for byte,
SHA-256 `9eae776bc87be391eb1c3fca26e71297641c25a00f72549ec3d37d508bc84af2`.
Separate full pack verifications succeed. A later completed-workspace sweep
also retires the baseline's 48 files without recomputing source values; this
reclaims disposable benchmark payloads after the comparison.

The slightly longer retirement run is retained in the record. One ordered
pair with small cached files does not establish a general time penalty,
speedup, cold-device rate or full-board footprint. The
local measurement record keeps commands,
raw coordinator reports, inventories, source digests and pack checks.

## Native completed-workspace cleanup, 2026-10-25

A separate check cleaned the retained native rooted 3×3 worker workspace from
solve epoch 1. Its 53,559 scores were already independently verified; no census
or worker score computation was repeated. Separate processes prepared a marker
and removed only its result file. The native coordinator then resumed that pair
and cleaned all 24 volumes, using the saved backend/routing without selector
flags. Across these calls, **48 payload files / 101,964,527 logical bytes** were
removed. The coordinator finished its 47 remaining unlinks in 1.560 seconds of
command wall time. Repeating cleanup removed zero files and computed zero rows.

| Workspace observation | Before cleanup | After cleanup |
| --- | ---: | ---: |
| Retained regular files, excluding linked native source | 148 | 124 |
| Logical file bytes | 210,034,613 | 108,092,453 |
| Allocated file bytes | 86,069,248 | 41,066,496 |
| Retained cleanup markers | 0 | 24 / 21,840 bytes |

The source separately retains 283,066,368 logical bytes in 86 files; its
phase, solve epoch, row counts, verifier count and action counters are unchanged
by cleanup. The 365,981-byte proof remains byte-identical to the reference and
passes reopened independent verification, with opening margin −3.

The retained 24 preparation journals account for 107,692,032 logical bytes.
They, source receipts/data and old immutable generations still need separate
collection mechanisms. This check measures completed-workspace cleanup, not a
fresh solve, simultaneous-worker speedup, peak working storage or large-device
deletion rate. `wait4` reported a 24,788,992-byte peak RSS for the coordinator
invocation; this is not a total concurrent-memory cap. The
local native measurement record
retains commands, resources, source hashes, verification scope and inventories.

The native adapter passes all 206 workspace release tests and 11 focused debug
checks: all new native cleanup cases, false-score recovery after cleanup, the
four-edge 5×5 tail, shared legacy receipt/unlink guards and four native CLI
flows. Clippy with warnings denied, formatting and Python syntax checks pass.
The original 22 Java reference files are unchanged. The record identifies the
exact debug scope; it does not claim a new complete workspace debug run.

No full 5×5 solve or enumeration is part of these checks. Native full-board
census size, solving-index footprint and full-solve compute estimates remain
unmeasured; removing transport files does not supply those missing measurements.
