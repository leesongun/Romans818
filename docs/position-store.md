# Compact mutable graph index

`PositionStore` stores one physical board representative for each fully
canonical graph. It deduplicates the same exact graph classes as
[the full-key store](graph-store.md), including capture-prefix score effects.
The board representation makes graph identities reconstructible without storing
their six full words in every row. This is a second transactional backend; the
full-key backend remains available for arbitrary abstract graph roots. Both can
publish the same immutable pack format.

## Use and resume

```sh
./target/release/shark tablebase build-position-store .build/small-position.r818db \
  --size 2 --cache-mb 1 --json
./target/release/shark tablebase status-position-store .build/small-position.r818db --json
./target/release/shark tablebase verify-position-store .build/small-position.r818db --json
./target/release/shark tablebase probe-position-store .build/small-position.r818db --json
./target/release/shark analyze --size 2 --position-store .build/small-position.r818db \
  --tb-cache-mb 1 --tt-mb 0 --depth 0 --nodes 1 --json
./target/release/shark tablebase pack-position-store .build/small-position.r818db \
  --output .build/small-position.r818gp --sort-mb 1 --scratch-mb 16
```

`build-position-store` accepts the same work, action, state, transaction, time,
and labeling budgets as `build-store`; defaults remain bounded. Resume the same
command and file. Source/policy arguments are optional on resume; explicit
mismatches are rejected. `--load GAME` and `--size N --drawn HEX` select a source
position. Capture prefixes are the default; `--plain-graphs` retains the
isomorphism-only reference recurrence. Labeling allowances can be raised without
changing persisted identities. Only complete verified stores supply exact
search leaves. Missing coverage falls back to search; data errors propagate.

The CLI identifies new databases as `position-store-v1`. Explicit
[score recomputation](worker-recovery.md) upgrades them to `position-store-v2`,
with a durable solve epoch and the same graph-row layout. `--position-store` is
mutually exclusive with `--graph-store`, `--graph-pack`, `--graph-shards`, and `--reduced-table`.
The handle remains open across interactive hints and moves. One process owns
each mutable database at a time. [Pack publication](graph-packs.md) revalidates a
source snapshot and externally sorts the reconstructed full identities with
bounded memory, live files, open inputs and logical scratch space. The resulting
immutable pack can be shared by processes without opening this mutable index.

## Lossless physical representatives

A board with `M` edges and `E` undrawn edges can be represented by its colex rank
in `C(M,E)`. The largest 5×5 layer, `C(60,30)`, needs 57 bits. Every graph reached
by cutting a board edge remains physically embeddable on that board.

Capture-prefix normalization also retains an embedding. The normalizer's
residual vertex permutation identifies the physical boxes that survive. Every
edge incident to a removed box was played by the capturing prefix, and no edge
between surviving boxes was played. Setting the removed boxes' incident edge
bits therefore reconstructs exactly the residual physical graph. Exhaustive
2×2 and sampled larger-board checks compare these physical cores and every
mapped action with the abstract graph transitions, including truncated labeling.

Before saving a representative, its physical graph must itself be fully
labelable within the stored allowance. A budget failure discards the entire
unfinished parent. It never publishes a partial canonical identity.

## Index and format

The redb multimap uses a nine-byte bucket key: remaining-edge count followed by
CRC64-ECMA of the six canonical graph words in big-endian order. **The hash is
only an index.** Every candidate is reconstructed, fully labeled, and compared
using its complete graph identity before returning a score or deduplicating a
discovery. Distinct colliding graphs remain distinct rows. The diagnostic hash
width API can force zero bits, putting every graph of a layer in one bucket.

Each multimap value contains a big-endian colex rank, using the minimum whole
number of bytes needed by its layer, followed by a signed score byte. The score
127 means unsolved; solved values must have the graph's coin parity and fit its
remaining coin count. Empty and full edge layers need zero rank bytes. A 5×5
row therefore needs at most nine value bytes and a shared nine-byte bucket key,
before B-tree and multimap overhead. No optimal-action code is stored: solve,
verification, and probes recompute all legal cuts to recover an optimal move.

The 152-byte identity starts with `R818PX01` (or `R818PX02` after an explicit
recovery restart) and includes board size, hash width,
source/core edge masks, and the graph root/policy/labeling configuration. It
uses separate `r818_position_meta_v1` and `r818_position_states_v1` tables; an
existing full-key file cannot be silently reinterpreted. Scores, owners, and
the mover before the source position are unnecessary for future-margin values.
Queries can use another embedding or board size if their normalized graph is
present in this index.

## Checkpoints and verification

The phases and exact recurrence are shared with the full-key store. Census
walks descending edge/hash/rank order; solve and verification walk ascending.
Children always have fewer edges. A restart cursor contains the bucket key and
physical rank, with zero padding in the common checkpoint layout. Score changes
cannot move a row across that cursor. Even colliding buckets are streamed one
candidate at a time rather than loaded into a whole-layer vector.

Immediate durable transactions publish complete parents and their cursor/counts
together. Process-exit tests recover committed multimap checkpoints and discard
uncommitted rows. Budget, cancellation, initialization retry, and labeling-budget
tests cover the phase transitions and resumes within colliding buckets.

Full verification reconstructs every graph, checks its bucket, score encoding,
normal form, unique graph identity, dependency closure, and Bellman maximum.
Probes recheck their local maximum in one immutable transaction. Tests with
valid database checksums reject false scores and duplicate isomorphic rows,
including duplicates accompanied by adjusted checkpoint counts. Every 2×2
position and recovered move agrees with independent full-score minimax; small
5×5 tails are compared independently under both policies with forced collisions.

`restart-position-solving` reuses a completed census and logically invalidates
scores through constant-size metadata. `--from-verified` also retains the
committed successful prefix of an interrupted or failed verification pass.
Fresh-cursor checks gate dependency reads and publication; earlier worker jobs
are rejected even if they have completed receipts. The separate
[recovery contract](worker-recovery.md) describes epochs, format compatibility,
snapshot reuse and the required final verification.

## Bounded calibration, 2026-10-24

A rooted 3×3 run, capped at 100,000 states, 200,000 graph operations, three
million actions, and 30 seconds, reproduced 53,559 cores and opening value −3.
Its census/solve/verify cycle attempted 2,132,706 actions and committed 160,677
graph operations in 1,256 transactions. With a 1 MiB cache it took 14.795 seconds;
reopened verification took 4.831 seconds and peaked at 9,076,736 bytes RSS.

The same 10,000-query sample against the verified repaired portable table had
9,999 covered queries, one explicit miss, and no value or action mismatches.
Depth-zero native analysis recovered the proved −3 margin and move ED in one
node with no search transposition table.

| Same 53,559-state result | Full-key index | Physical-representative index |
| --- | ---: | ---: |
| Actual key/value bytes | 2,838,627 | 693,621 |
| Occupied table bytes, including tree metadata | 3,367,738 | 1,627,736 |
| Allocated table pages, including fragmentation | 5,189,632 | 2,371,584 |
| Whole file after reopen/close | 9,285,632 | 8,433,664 |
| Measured complete pipeline seconds | 10.478 | 14.795 |

Record bytes fall 75.6% and occupied table bytes fall 51.7%. File capacity is a
separate quantity: redb retains spare/free space and can allocate more during
close. The new application reported 4,608,000 bytes before its initial close,
but the closed file was 8,679,424 bytes. After reopened verification/close it
was 8,433,664. Compaction on diagnostic copies left 8,155,136 bytes for this
backend and 9,285,632 for the reference. A claimed stable 4.61 MB final file
would therefore be misleading. The layout inspector sums actual key/value
lengths; redb's multimap `stored_bytes` field counts bucket keys as metadata.

These tiny warm-cache jobs measure a storage/CPU tradeoff, not full-board I/O,
worker scaling, or a full-game compression ratio. The current backend pays for
reconstructing every candidate identity. The
local measurement record includes commands,
resource counters, file digests, and both occupied/capacity measurements.

## Scope

Completion proves the normalized root DAG, not coverage of all raw positions.
The known rooted 3×3 coverage gap remains explicit. The bounded measurement
record is local here.

This backend still has one mutable file and one writer. Its
[sharded publisher](sharded-packs.md) now bounds immutable publication scratch
by the largest edge/hash partition. [Worker jobs](graph-workers.md) support
parallel layer evaluation and checkpointed ordered ingestion, retaining final
independent verification. [Incremental catalogs](incremental-shards.md) now reuse
old parts and validate appended layers. The separate [mutable shard backend](mutable-shards.md)
now provides a serial census/solve/verify pipeline with file/cache caps and
cross-file redo. Its worker/publication integration, distributed
coordination, scalable coverage completion, and a representative
full-board count remain unfinished. No full 5×5 solve or enumeration was started.

[Packed worker volumes](packed-jobs.md) reuse the same ordered ingestion
receipts through virtual job/result streams. A separate bound volume cursor
skips completed tasks after restart. The source still verifies every recurrence
before becoming exact. Worker result databases are separate from this mutable
index and have their own transactional checkpoints and cache.
Input [preparation](preparation.md) also checkpoints against the immutable census.
It permits source solving to advance only through its published prefix while a
layer is still being prepared, retaining the exact epoch and configuration fences.
