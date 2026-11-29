# Publication from mutable shards

The sharded physical-representative index can publish the same immutable packs
and catalogs as `PositionStore`. Workers and search readers consume those
artifacts without opening the mutable source. Export reconstructs full graph
identities directly from the sharded rows; it does not build an intermediate
single-file solving index.

## Commands

These examples use only a small 2×2 source:

```sh
./target/release/shark tablebase build-mutable-shards .build/native2 \
  --size 2 --partition-bits 1 --cache-mb 5 --open-shards 4 \
  --apply-shards 10000 --no-time-limit
./target/release/shark tablebase pack-mutable-shards .build/native2 \
  --output .build/native2.r818gp --cache-mb 5 --open-shards 4 \
  --sort-mb 1 --scratch-mb 16 --no-time-limit
./target/release/shark tablebase shard-mutable-store .build/native2 \
  --output .build/native2.r818gs --shard-bits 2 --max-remaining 3 \
  --cache-mb 5 --open-shards 4 --sort-mb 1 --scratch-mb 1 --no-time-limit
./target/release/shark tablebase extend-mutable-shards .build/native2 \
  --output .build/native2.r818gs --shard-bits 2 \
  --cache-mb 5 --open-shards 4 --sort-mb 1 --scratch-mb 1 --no-time-limit
./target/release/shark tablebase verify-shards .build/native2.r818gs \
  --cache-mb 1 --open-parts 1 --no-time-limit
./target/release/shark analyze --size 2 --graph-shards .build/native2.r818gs \
  --tb-cache-mb 1 --shard-open-parts 1 --depth 0 --nodes 1 --tt-mb 0 --json
```

The source's `--partition-bits` and the publisher's `--shard-bits` can differ.
Both coarse and fine output routing work because the source scan preserves
global edge/hash/rank order across input files. Full graph keys are externally
sorted within each selected output partition. Zero-bit diagnostic hashes retain
all colliding identities.

Outputs must lie outside the mutable source directory. New artifact generation
and sorting occur in private staging locations. Pack replacement and catalog
replacement happen only after successful checks and syncing. Publication
failure preserves the previous destination and removes the unpublished staging
generation. Existing immutable readers retain their old files after an extension.

## Source consistency and scores

The source operation gate is held from preflight through publication. Census,
solving and verification writes wait until export finishes; source graph rows,
catalog revisions, progress and solve epoch remain consistent throughout the
scan. Metadata and individual shard read transactions are short; the gate
provides quiescence without keeping every shard open or pinning an old snapshot
of every database.

A pending redo journal or unfinished census cannot publish. Full export also
requires completed source verification and an exact selected-row count. A
`--max-remaining` export can publish a solved, closed lower prefix while solving
is unfinished. Score-epoch freshness checks run before reading that prefix:
old score bytes above the current solve cursor cannot enter a pack or catalog.
Rows must reconstruct and fully label correctly, have normal-form identities,
have valid scores and be unique in their graph bucket.

Fresh whole/partial exports recompute every selected Bellman value using the
common recurrence and exact reconstructed child identities. Incremental catalog
extension streams only layers above its inherited bound and checks the new
rows against the combined immutable catalog before publication. Matching bounds
produce a no-op after identity/coverage checks. Earlier generation files are
retained; automatic unused-generation retirement is still separate work.

The shared `PartSorter` owns per-part sorting, scratch/artifact accounting,
scoped pack encoding and report aggregation for both mutable-index backends.
Each source adapter supplies its own snapshot/freshness and value checks. This
keeps output format and atomic replacement behavior common to the old and new
index layouts.

## Resource limits

Source cache and open shard limits keep the meanings documented for
[mutable shards](mutable-shards.md). `--shard-mb` and `--control-mb` are the caps
used when opening source files. Planning, sort buffers, pack buffers, immutable
verification caches and process/OS memory are additional to the redb cache.

Sort buffer, logical scratch bytes, merge fan-in, per-output-part records,
artifact bytes, selected states, graph work, actions and cooperative elapsed
time are bounded separately. Incremental state/artifact limits cover new data;
work also includes union verification. A no-op writes no new artifacts. The
immutable writer uses its own bounded reader during union verification, in
addition to source shard handles and sort inputs.

A global pack still uses a whole-selection external sort. The sharded publisher
limits transient sort data by its largest output partition. Neither choice
removes the source index or earlier immutable generations. Database spare
capacity and filesystem allocation remain separate from row/scratch payloads.
Export is not resumable; source census/solve/verification remains resumable.

## Rooted 3×3 calibration

An already verified 53,559-row source supplied these sequential release runs.
Source routing used two hash-prefix bits; output routing used four. The source
had a 65 MiB aggregate database cache, at most 64 open shard handles and 64 MiB
individual file caps. Sorting used a 1 MiB record buffer and merge fan-in two.
Every command was bounded by state/work/action/time limits; no new census ran.

| Operation | Reported work seconds | Command wall seconds | Peak process RSS | Output |
| --- | ---: | ---: | ---: | --- |
| Full global pack | 4.909 | 5.153 | 49,414,144 bytes | 365,981 bytes / 53,559 rows |
| Initial catalog through layer 8 | 0.606 | 0.701 | 24,363,008 bytes | 33,421 bytes / 294 rows / 64 parts |
| Extend catalog through the root | 4.976 | 5.197 | 49,053,696 bytes | 583,439 bytes / 53,559 rows / 293 parts |
| Reopened global-pack verification | 1.970 | 1.974 | 3,637,248 bytes | All 53,559 rows checked |
| Reopened catalog verification | 2.250 | 2.255 | 5,718,016 bytes | All 53,559 rows checked |

The global pack is byte-identical to the earlier single-file reference,
SHA-256 `9eae776bc87be391eb1c3fca26e71297641c25a00f72549ec3d37d508bc84af2`.
Its peak logical staging was 5,355,996 bytes. The initial catalog used 1,338
bytes peak staging; extension used 37,642. Extension reused 294 rows and
their 64 old parts, wrote 53,265 new rows, and charged 559,490 new artifact
bytes. A repeated full bound with zero state/work budgets wrote zero new bytes.

Both artifact types returned margin −3 and move ED in one search node at depth
zero with no search transposition table. Source phase, epoch, row counts, action
counter, verified count and root value were identical before and after all
operations. The retained output contains 295 files totaling 949,420 logical
bytes and 1,794,048 allocated bytes, including the global pack. Source database
capacity and OS file cache are additional. Neither mutable source rows nor
needed old generation parts were retired.

These are warm small-file observations, not an isolated performance comparison
with the earlier publisher or representative full-board I/O. Commands,
configurations, source hashes and validation evidence are retained in the
local measurement record.

The complete release workspace passes 194 tests. Debug validation passes 47
affected library/native/position/publication checks and the new CLI lifecycle
check; Clippy and formatting pass. New tests compare complete 2×2 values/moves
with independent absolute-score minimax under both policies, force hash
collisions, compare reference pack bytes, retain old prefix readers, reject
pending/unsolved/stale data, preserve artifacts across quotas/cancellation and
false scores, and publish only a four-edge 5×5 tail. An existing independent
worker also consumes native-published lower shards successfully. The record
retains the initial prefix-reader test failure and correction.

This adapter supplies shared inputs to existing workers. [Native worker integration](native-workers.md)
now connects packed preparation, result ingestion and local coordinator state,
including consumed-transport retirement. It does not establish a native full
5×5 state count, production throughput, a months-long ETA or strong general
playing strength. No full 5×5 solve or census is launched by these examples.
